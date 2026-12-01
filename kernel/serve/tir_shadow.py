"""Ephemeral copy-on-write Shadow Workspace for Basalt Tier 1 TIR (`sandbox_patch`, `sandbox_test`, `sandbox_diff`, `sandbox_shell`).

Allows Inkling to apply edits to an isolated `/tmp/basalt-shadow-*` copy of a repo and run
allowlisted verifiers (`unittest`, `pytest`, `py_compile`, `beancount`) or full air-gapped
bubblewrap (`bwrap`) shell commands (`sandbox_shell`) mid-thought until 100% green —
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

MAX_SHADOW_FILES = 1500
MAX_SHADOW_BYTES = 48 * 1024 * 1024
MAX_SINGLE_FILE_BYTES = 2 * 1024 * 1024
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
        sid = session_id or "default"
        # Sticky shadow repo: if a follow-up sandbox_* call omits repo or passes the bare
        # workspace root while this session already has an active shadow repo, reuse it.
        with self._lock:
            self._evict_expired()
            if not repo_raw or (
                isinstance(repo_raw, str)
                and Path(os.path.realpath(repo_raw)) in self.policy.allowed_roots
            ):
                active = [v for (k_sid, _), v in self._entries.items() if k_sid == sid]
                if len(active) == 1:
                    active[0]["touched"] = time.monotonic()
                    return active[0]
                if len(active) > 1:
                    latest = max(active, key=lambda e: e["touched"])
                    latest["touched"] = time.monotonic()
                    return latest

        orig_root = self.policy.check_path(repo_raw, cwd=cwd)
        if not orig_root.is_dir():
            orig_root = orig_root.parent
            orig_root = self.policy.check_path(orig_root, cwd=cwd)
        # Refuse copying the entire home directory directly — require a project subdir
        if orig_root in self.policy.allowed_roots:
            raise PolicyDenied("sandbox_patch requires a specific project subdirectory, not the workspace root")

        key = (sid, str(orig_root))
        with self._lock:
            self._evict_expired()
            if key in self._entries:
                self._entries[key]["touched"] = time.monotonic()
                return self._entries[key]

            shadow_root = Path(tempfile.mkdtemp(prefix="basalt-shadow-"))
            os.chmod(shadow_root, 0o700)
            copied_files = 0
            copied_bytes = 0
            skipped_cap = 0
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
                            skipped_cap += 1
                            continue
                        if copied_files >= MAX_SHADOW_FILES or copied_bytes + st.st_size > MAX_SHADOW_BYTES:
                            skipped_cap += 1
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
                "skipped_cap": skipped_cap,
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

    @staticmethod
    def _build_bwrap_test_argv(
        bwrap_bin: str,
        shadow_root: Path,
        inner_argv: list[str],
        *,
        extra_ro_binds: list[str] | None = None,
    ) -> list[str]:
        argv = [
            bwrap_bin,
            "--unshare-net",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--die-with-parent",
            "--new-session",
        ]
        seen_ro: set[str] = set()
        for ro_dir in ("/usr", "/bin", "/lib", "/lib64", "/sbin", "/etc/alternatives"):
            if os.path.exists(ro_dir) and ro_dir not in seen_ro:
                argv.extend(["--ro-bind", ro_dir, ro_dir])
                seen_ro.add(ro_dir)
        for ro_dir in (extra_ro_binds or []):
            if ro_dir and os.path.exists(ro_dir) and ro_dir not in seen_ro:
                argv.extend(["--ro-bind", ro_dir, ro_dir])
                seen_ro.add(ro_dir)
        argv.extend([
            "--bind", str(shadow_root), "/work",
            "--chdir", "/work",
            "--tmpfs", "/tmp",
            "--proc", "/proc",
            "--dev", "/dev",
            "--clearenv",
            "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin",
            "--setenv", "HOME", "/tmp",
            "--setenv", "PYTHONDONTWRITEBYTECODE", "1",
            "--setenv", "PYTHONPATH", "/work",
            "--setenv", "TERM", "dumb",
            "--",
        ])
        argv.extend(inner_argv)
        return argv

    def sandbox_test(self, params: dict[str, Any]) -> str:
        sid = str(params.get("session_id") or "default")
        repo = params.get("repo") or params.get("path")
        runner = str(params.get("runner") or "unittest").strip().lower()
        target = str(params.get("target") or "").strip()
        timeout_s = max(1.0, min(10.0, float(params.get("timeout_s") or 6.0)))

        entry = self._ensure_shadow(sid, repo, params.get("cwd"))
        shadow_root: Path = entry["shadow_root"]
        orig_root: Path = entry["orig_root"]

        if target and not TARGET_TOKEN_RE.match(target):
            raise PolicyDenied(f"invalid test target token: {target!r}")

        # Prefer the project's own .venv/venv if present, else Basalt's Python.
        py_exe = sys.executable
        for vdir in (orig_root / ".venv", orig_root / "venv"):
            cand = vdir / "bin" / "python"
            if cand.exists():
                py_exe = str(cand)
                break

        bwrap_bin = shutil.which("bwrap") or "/usr/bin/bwrap"
        use_bwrap = os.path.isfile(bwrap_bin)

        def _shadow_target_path(rel_or_abs: str) -> tuple[Path, str]:
            f_path, rel = self._resolve_shadow_file(entry, rel_or_abs)
            return f_path, f"/work/{rel}"

        extra_ro_binds: list[str] = []
        if runner == "unittest":
            if not target:
                inner_argv = [py_exe, "-m", "unittest", "discover", "-s", ".", "-v"]
            elif (shadow_root / target).is_dir():
                inner_argv = [py_exe, "-m", "unittest", "discover", "-s", target, "-v"]
            else:
                inner_argv = [py_exe, "-m", "unittest", "-v", target]
        elif runner == "pytest":
            inner_argv = [py_exe, "-m", "pytest", "-q"] + ([target] if target else [])
        elif runner == "py_compile":
            if not target:
                return "ERROR: runner='py_compile' requires 'target' file"
            f_path, work_path = _shadow_target_path(target)
            inner_argv = [py_exe, "-m", "py_compile", work_path if use_bwrap else str(f_path)]
        elif runner == "beancount":
            if not target:
                return "ERROR: runner='beancount' requires 'target' .beancount file"
            f_path, work_path = _shadow_target_path(target)
            bearden_py = Path.home() / "client-ledger/.venv/bin/python"
            if bearden_py.exists():
                py_exe = str(bearden_py)
            check_code = (
                "import sys; from beancount import loader; "
                "entries, errs, _ = loader.load_file(sys.argv[1]); "
                "print(f'entries={len(entries)} errors={len(errs)}'); "
                "[print(f'line {(e.source or {}).get(\"lineno\",\"?\")}: {e.message}') for e in errs[:10]]; "
                "sys.exit(1 if errs else 0)"
            )
            inner_argv = [py_exe, "-c", check_code, work_path if use_bwrap else str(f_path)]
        else:
            return f"ERROR: unsupported sandbox_test runner={runner!r} (use unittest, pytest, py_compile, beancount)"

        # Mount venv root read-only inside bwrap if python lives outside /usr
        for candidate_root in {str(Path(py_exe).parent.parent), str(Path(py_exe).resolve().parent.parent)}:
            if candidate_root and not candidate_root.startswith(("/usr", "/bin", "/lib")):
                extra_ro_binds.append(candidate_root)

        env = {
            "PATH": os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"),
            "HOME": str(shadow_root),
            "PYTHONDONTWRITEBYTECODE": "1",
            "PYTHONPATH": str(shadow_root),
        }

        def _run_host_fallback() -> subprocess.CompletedProcess[str]:
            host_argv = [
                str(shadow_root / a[len("/work/"):]) if isinstance(a, str) and a.startswith("/work/") else a
                for a in inner_argv
            ]
            return subprocess.run(
                host_argv,
                cwd=str(shadow_root),
                capture_output=True,
                text=True,
                timeout=timeout_s,
                env=env,
                preexec_fn=_test_preexec(cpu_s=int(timeout_s) + 2, mem_mib=1024),
                check=False,
            )

        try:
            if use_bwrap:
                bwrap_argv = self._build_bwrap_test_argv(
                    bwrap_bin, shadow_root, inner_argv, extra_ro_binds=extra_ro_binds,
                )
                proc = subprocess.run(
                    bwrap_argv,
                    capture_output=True,
                    text=True,
                    timeout=timeout_s,
                    preexec_fn=_test_preexec(cpu_s=int(timeout_s) + 2, mem_mib=1536),
                    check=False,
                )
                if (
                    proc.returncode != 0
                    and "Creating new namespace failed" in (proc.stderr or "")
                    and os.environ.get("BASALT_TEST_ALLOW_NO_BWRAP") == "1"
                ):
                    proc = _run_host_fallback()
            else:
                if os.environ.get("BASALT_TEST_ALLOW_NO_BWRAP") != "1":
                    return "ERROR: bubblewrap (bwrap) is required for sandbox_test isolation"
                proc = _run_host_fallback()
        except subprocess.TimeoutExpired:
            return f"ERROR: sandbox_test({runner}) timed out after {timeout_s:.1f}s"
        except FileNotFoundError as e:
            return f"ERROR: test runner binary not found: {e}"

        combined = ((proc.stdout or "") + "\n" + (proc.stderr or "")).strip()
        combined = redact_secrets(combined)
        trunc_warn = ""
        if entry.get("skipped_cap", 0) > 0:
            trunc_warn = f"\n[WARNING: shadow workspace skipped {entry['skipped_cap']} file(s) due to shadow cap ({MAX_SHADOW_FILES} files / {MAX_SHADOW_BYTES // (1024 * 1024)} MiB)]"
        if proc.returncode == 0:
            entry["last_test_passed"] = True
            entry["last_test_summary"] = f"{runner}" + (f" {target}" if target else "")
            return f"PASS (exit=0, shadow workspace):{trunc_warn}\n{combined[-2400:]}"
        entry["last_test_passed"] = False
        entry["last_test_summary"] = f"{runner} exit={proc.returncode}"
        return f"ERROR: FAIL (exit={proc.returncode}, shadow workspace):{trunc_warn}\n{combined[-2400:]}"

    def _snapshot_shadow_hashes(self, shadow_root: Path) -> dict[str, tuple[int, int]]:
        snap: dict[str, tuple[int, int]] = {}
        for dp, dnames, fnames in os.walk(shadow_root, followlinks=False):
            dnames[:] = [d for d in dnames if d not in SKIP_COPY_DIRS]
            dpath = Path(dp)
            for fn in fnames:
                fp = dpath / fn
                if fp.is_symlink():
                    continue
                try:
                    st = fp.stat()
                except OSError:
                    continue
                if st.st_size > MAX_SINGLE_FILE_BYTES:
                    continue
                rel = fp.relative_to(shadow_root).as_posix()
                snap[rel] = (st.st_mtime_ns, st.st_size)
        return snap

    def _sync_new_shadow_files(self, entry: dict[str, Any], before_snap: dict[str, tuple[int, int]]) -> int:
        """Register only files actually created, modified, or deleted by sandbox_shell
        so sandbox_diff shows exact deltas without listing untouched repo files."""
        shadow_root: Path = entry["shadow_root"]
        orig_root: Path = entry["orig_root"]
        after_snap = self._snapshot_shadow_hashes(shadow_root)
        changed = 0
        for rel, meta in after_snap.items():
            if before_snap.get(rel) == meta:
                continue
            changed += 1
            if rel not in entry["originals"]:
                orig_fp = orig_root / rel
                fp = shadow_root / rel
                try:
                    if orig_fp.exists():
                        raw_orig = orig_fp.read_bytes()
                        if b"\x00" not in raw_orig[:4096]:
                            entry["originals"][rel] = raw_orig.decode("utf-8", errors="replace")
                    else:
                        raw_new = fp.read_bytes()
                        if b"\x00" not in raw_new[:4096]:
                            entry["originals"][rel] = ""
                except OSError:
                    pass
        for rel in before_snap:
            if rel not in after_snap:
                changed += 1
                if rel not in entry["originals"]:
                    orig_fp = orig_root / rel
                    try:
                        if orig_fp.exists():
                            raw_orig = orig_fp.read_bytes()
                            if b"\x00" not in raw_orig[:4096]:
                                entry["originals"][rel] = raw_orig.decode("utf-8", errors="replace")
                    except OSError:
                        pass
        return changed

    def sandbox_shell(self, params: dict[str, Any]) -> str:
        """Run an arbitrary bash command inside an air-gapped bubblewrap (`bwrap`) sandbox
        over the ephemeral shadow copy mounted at `/work`.

        Security guarantees:
          - `--unshare-net --unshare-pid --unshare-ipc --unshare-uts --die-with-parent --new-session`
          - `--clearenv` (no host tokens/API keys in env)
          - Host `/home`, `/etc`, `/var`, `/root` are NOT mounted at all
          - Only read-only `/usr`, `/bin`, `/lib`, `/lib64`, `/sbin`, `/etc/alternatives` + writable shadow `/work`
          - Real host workspace files are NEVER mutated; edits show up in `sandbox_diff`
        """
        sid = str(params.get("session_id") or "default")
        repo = params.get("repo") or params.get("path") or params.get("cwd")
        command = str(params.get("command") or "").strip()
        if not command:
            return "ERROR: sandbox_shell requires a non-empty 'command' string"
        if len(command) > 4000:
            return "ERROR: sandbox_shell command exceeds 4000 chars"
        timeout_s = max(1.0, min(15.0, float(params.get("timeout_s") or 8.0)))

        bwrap_bin = shutil.which("bwrap") or "/usr/bin/bwrap"
        if not os.path.isfile(bwrap_bin):
            return "ERROR: bubblewrap (bwrap) is not installed on host"

        entry = self._ensure_shadow(sid, repo, params.get("cwd"))
        shadow_root: Path = entry["shadow_root"]
        before_snap = self._snapshot_shadow_hashes(shadow_root)

        argv = [
            bwrap_bin,
            "--unshare-net",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--die-with-parent",
            "--new-session",
        ]
        for ro_dir in ("/usr", "/bin", "/lib", "/lib64", "/sbin", "/etc/alternatives"):
            if os.path.exists(ro_dir):
                argv.extend(["--ro-bind", ro_dir, ro_dir])
        argv.extend([
            "--bind", str(shadow_root), "/work",
            "--chdir", "/work",
            "--tmpfs", "/tmp",
            "--proc", "/proc",
            "--dev", "/dev",
            "--clearenv",
            "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin",
            "--setenv", "HOME", "/tmp",
            "--setenv", "PYTHONDONTWRITEBYTECODE", "1",
            "--setenv", "PYTHONPATH", "/work",
            "--setenv", "TERM", "dumb",
            "--",
            "/bin/bash", "-c", command,
        ])

        try:
            proc = subprocess.run(
                argv,
                capture_output=True,
                text=True,
                timeout=timeout_s,
                preexec_fn=_test_preexec(cpu_s=int(timeout_s) + 2, mem_mib=1536),
                check=False,
            )
        except subprocess.TimeoutExpired:
            return f"ERROR: sandbox_shell timed out after {timeout_s:.1f}s"
        except OSError as e:
            return f"ERROR: sandbox_shell failed to launch bwrap: {e}"

        changed = self._sync_new_shadow_files(entry, before_snap)
        if changed > 0:
            entry["last_test_passed"] = None
            entry["last_test_summary"] = ""

        combined = ((proc.stdout or "") + ("\n[stderr]\n" + proc.stderr if proc.stderr else "")).strip()
        combined = redact_secrets(combined)
        if len(combined) > 3200:
            combined = combined[:1400] + f"\n... [truncated {len(combined) - 2800} chars] ...\n" + combined[-1400:]
        change_note = f", {changed} shadow file(s) changed" if changed > 0 else ""
        if proc.returncode == 0:
            return f"OK (exit=0, bwrap /work{change_note}):\n{combined}" if combined else f"OK (exit=0, bwrap /work{change_note})"
        return f"EXIT {proc.returncode} (bwrap /work{change_note}):\n{combined}" if combined else f"EXIT {proc.returncode} (bwrap /work{change_note})"
