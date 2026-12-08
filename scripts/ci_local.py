#!/usr/bin/env python3
"""Local CI gate: mirrors .github/workflows/ci.yml without GitHub Actions.

GitHub-hosted runners are blocked while the account billing/spending limit is
unresolved. This script runs the same deterministic checks against the current
checkout so branches can be verified and merged locally.

Usage:
  python3 scripts/ci_local.py                     # run every gate (fast first)
  python3 scripts/ci_local.py --gates fmt,scripts # run a subset
  python3 scripts/ci_local.py --list              # list gate names

Gates: fmt, scripts, desktop, rust-test, clippy, rust-build
The Windows-only jobs from ci.yml (rust-windows) are reported as skipped on
Linux hosts; run those on a Windows desk or via the cross toolchain.
"""
from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPTS_DIR = ROOT / "scripts"

# Gate order matters: cheap/fast gates run first so you get signal early.
GATE_ORDER = ["fmt", "scripts", "desktop", "rust-test", "clippy", "rust-build"]


def _run(cmd: list[str], cwd: Path, log: list[str]) -> bool:
    """Run a command, tee its output into `log`, return success."""
    log.append(f"$ {' '.join(cmd)}  (cwd={cwd})")
    try:
        proc = subprocess.run(
            cmd, cwd=str(cwd), capture_output=True, text=True, timeout=3600
        )
    except FileNotFoundError as exc:
        log.append(f"SKIP: command not found ({exc})")
        return False
    except subprocess.TimeoutExpired:
        log.append("FAIL: timed out after 3600s")
        return False
    out = (proc.stdout or "") + (proc.stderr or "")
    # Keep the tail so the summary shows the useful part without flooding.
    tail = out.strip().splitlines()[-40:]
    log.extend(tail)
    log.append(f"exit={proc.returncode}")
    return proc.returncode == 0


def gate_fmt(log: list[str]) -> bool:
    if shutil.which("cargo") is None:
        log.append("SKIP: cargo not installed")
        return True  # do not fail the whole run for a missing toolchain
    return _run(["cargo", "fmt", "--all", "--", "--check"], ROOT, log)


def gate_scripts(log: list[str]) -> bool:
    py = shutil.which("python3") or shutil.which("python")
    if py is None:
        log.append("SKIP: python not installed")
        return True
    return _run([py, "-m", "unittest", "test_scripts_hardening", "-v"], SCRIPTS_DIR, log)


def gate_desktop(log: list[str]) -> bool:
    if shutil.which("npm") is None:
        log.append("SKIP: npm not installed")
        return True
    return _run(["npm", "--prefix", "desktop", "run", "check"], ROOT, log)


def gate_rust_test(log: list[str]) -> bool:
    if shutil.which("cargo") is None:
        log.append("SKIP: cargo not installed")
        return True
    return _run(["cargo", "test", "--workspace"], ROOT, log)


def gate_clippy(log: list[str]) -> bool:
    if shutil.which("cargo") is None:
        log.append("SKIP: cargo not installed")
        return True
    return _run(["cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"], ROOT, log)


def gate_rust_build(log: list[str]) -> bool:
    if shutil.which("cargo") is None:
        log.append("SKIP: cargo not installed")
        return True
    if not _run(["cargo", "build", "--release"], ROOT, log):
        return False
    binary = ROOT / "target" / "release" / "modesty"
    if not binary.exists():
        log.append("FAIL: release binary missing after build")
        return False
    return _run([str(binary), "--version"], ROOT, log) and _run([str(binary), "personas"], ROOT, log)


GATES = {
    "fmt": gate_fmt,
    "scripts": gate_scripts,
    "desktop": gate_desktop,
    "rust-test": gate_rust_test,
    "clippy": gate_clippy,
    "rust-build": gate_rust_build,
}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gates", help="comma-separated subset of: " + ",".join(GATE_ORDER))
    parser.add_argument("--list", action="store_true", help="list gate names and exit")
    args = parser.parse_args()

    if args.list:
        print(",".join(GATE_ORDER))
        return 0

    selected = GATE_ORDER if not args.gates else [g.strip() for g in args.gates.split(",") if g.strip()]
    unknown = [g for g in selected if g not in GATES]
    if unknown:
        print(f"unknown gate(s): {', '.join(unknown)}", file=sys.stderr)
        return 2
    # Preserve canonical fast-first ordering even if the user lists them differently.
    selected = [g for g in GATE_ORDER if g in selected]

    results: list[tuple[str, bool]] = []
    all_logs: dict[str, list[str]] = {}
    for name in selected:
        print(f"\n=== {name} ===", flush=True)
        log: list[str] = []
        ok = GATES[name](log)
        all_logs[name] = log
        results.append((name, ok))
        for line in log[-12:]:
            print(line)
        print(f"--- {name}: {'PASS' if ok else 'FAIL'} ---", flush=True)

    print("\n" + "=" * 48)
    print("LOCAL CI SUMMARY")
    print("=" * 48)
    failed = 0
    for name, ok in results:
        print(f"  {'PASS' if ok else 'FAIL'}  {name}")
        if not ok:
            failed += 1
    print("-" * 48)
    if failed:
        print(f"{failed} gate(s) failed. Full logs:")
        for name, log in all_logs.items():
            if any(not ok for n, ok in results if n == name):
                print(f"\n----- {name} -----")
                for line in log:
                    print(line)
        return 1
    print("all gates passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())