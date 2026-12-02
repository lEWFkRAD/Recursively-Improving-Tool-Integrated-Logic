"""Security policy, path jail, secret redaction, and read-only command classifier for Basalt Tier 1 TIR.

Single source of truth enforced by the isolated TIR worker daemon (`tir_worker.py`) and
Hermes transparent read-only interceptor (`tir_kernel.py`).
"""
from __future__ import annotations

import fnmatch
import os
import re
import shlex
import tomllib
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any


class PolicyDenied(PermissionError):
    """Raised when a path, command, or probe violates the Tier 1 read-only security policy."""


DEFAULT_ALLOWED_ROOTS = ("/home/user",)

# Directory names denied anywhere beneath an allowed root (case-insensitive).
DENIED_DIR_NAMES = frozenset({
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".pki",
    ".password-store",
    ".android",
    ".buzz",
    "browser-profile",
    "secrets",
    "credentials",
    "private",
    "mac-mini-backup",
    "backups",
})

# Path prefixes (relative to allowed root, POSIX lowercased) that contain client PII or auth stores.
DENIED_REL_PREFIXES = (
    "client-ledger/clients",
    "client-portal/clients",
    "va-claims-catalog",
    "veterans-pipeline",
    ".claude/backups",
    ".hermes/backups",
    ".hermes/browser-profile",
    ".hermes/bot_relay",
    ".codex/sessions",
)

# Filename glob patterns denied everywhere (case-insensitive).
DENIED_FILE_GLOBS = (
    ".env",
    ".env.*",
    "*.env",
    "*.env.*",
    "*secret*",
    "*credential*",
    "*password*",
    "*passwd*",
    "*apikey*",
    "*api_key*",
    ".*token*",
    "*_token",
    "*_token.*",
    "*token.txt",
    "*token.json",
    "*.token",
    "auth.json",
    "auth.json.*",
    "*.key",
    "*.pem",
    "*.p12",
    "*.pfx",
    "*.jks",
    "*.kdbx",
    "id_rsa*",
    "id_ed25519*",
    "id_ecdsa*",
    "id_dsa*",
    "authorized_keys*",
    "known_hosts*",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".pgpass",
    ".claude.json*",
    "*-rk.txt",
    "*-key.txt",
    ".fleet-key-*",
    "forge_token",
    "config.yaml*",  # Hermes config.yaml contains provider API keys
)

# Secret-like substrings scrubbed from tool outputs as defense-in-depth.
_SECRET_PATTERNS = (
    re.compile(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----"),
    re.compile(r"\b(sk-[A-Za-z0-9_-]{16,})\b"),
    re.compile(r"\b(rk_(?:live|test)_[A-Za-z0-9]{16,})\b"),
    re.compile(r"\b(pk_(?:live|test)_[A-Za-z0-9]{16,})\b"),
    re.compile(r"\b(gh[pousr]_[A-Za-z0-9]{20,})\b"),
    re.compile(r"\b(AIza[0-9A-Za-z_-]{30,})\b"),
    re.compile(r"\b(xox[baprs]-[0-9A-Za-z-]{16,})\b"),
    re.compile(r"(?i)(api[_-]?key|secret|token|password|bearer)\s*[:=]\s*['\"]?([A-Za-z0-9_\-./+=]{20,})['\"]?"),
)

# Shell metacharacters that immediately disqualify a terminal command from Tier 1 interception.
# Note: a single pipe `|` is parsed explicitly below into a pure-Python in-worker post-filter (zero shell!).
_SHELL_META_RE = re.compile(r"[;&><`\n\r]|\|\||\$\(|\$\{")

# Valid systemd unit / identifier token.
UNIT_NAME_RE = re.compile(r"^[A-Za-z0-9@._:-]{1,128}$")
GIT_REV_RE = re.compile(r"^[A-Za-z0-9._~^/@-]{1,80}$")

# Safe git read-only subcommands.
ALLOWED_GIT_SUBCMDS = frozenset({"status", "diff", "log", "branch", "rev-parse", "show"})

# Forbidden find flags (execution / mutation).
FORBIDDEN_FIND_FLAGS = frozenset({
    "-exec", "-execdir", "-ok", "-okdir", "-delete",
    "-fls", "-fprint", "-fprint0", "-fprintf",
})

# Forbidden rg/grep flags (preprocessor / arbitrary command).
FORBIDDEN_GREP_FLAGS = frozenset({"--pre", "--pre-glob", "-f", "--file"})


def redact_secrets(text: str) -> str:
    """Scrub secret-looking tokens/keys from any output text."""
    if not text:
        return text
    out = text
    for i, pat in enumerate(_SECRET_PATTERNS):
        if i == len(_SECRET_PATTERNS) - 1:
            out = pat.sub(r"\1=[REDACTED]", out)
        else:
            out = pat.sub("[REDACTED_SECRET]", out)
    return out


@dataclass(frozen=True)
class TirPolicy:
    allowed_roots: tuple[Path, ...] = field(
        default_factory=lambda: tuple(Path(os.path.realpath(r)) for r in DEFAULT_ALLOWED_ROOTS)
    )
    extra_denied_prefixes: tuple[str, ...] = ()
    denied_subpaths: tuple[str, ...] = ()
    allow_reads: bool = True
    no_rsi_export: bool = False
    scope_name: str = "default"
    max_output_chars: int = 4096
    max_read_lines: int = 160
    max_file_bytes: int = 256 * 1024
    max_list_entries: int = 150
    max_search_matches: int = 60

    @classmethod
    def from_roots(cls, roots: list[str] | tuple[str, ...], **kwargs) -> "TirPolicy":
        resolved = tuple(Path(os.path.realpath(r)) for r in roots if r)
        if not resolved:
            raise ValueError("TirPolicy requires at least one allowed root")
        return cls(allowed_roots=resolved, **kwargs)

    def default_root(self) -> Path:
        if not self.allowed_roots:
            raise PolicyDenied(f"scope '{self.scope_name}' has no allowed roots")
        return self.allowed_roots[0]

    def _matched_root(self, resolved: Path) -> Path | None:
        for root in self.allowed_roots:
            try:
                resolved.relative_to(root)
                return root
            except ValueError:
                continue
        return None

    def _is_denied_absolute(self, resolved: Path) -> str | None:
        """Check absolute/home-expanded entries in denied_subpaths or extra_denied_prefixes."""
        for raw in self.denied_subpaths + self.extra_denied_prefixes:
            if not raw:
                continue
            s = str(raw).strip()
            if s.startswith("/") or s.startswith("~"):
                denied_abs = Path(os.path.realpath(os.path.expanduser(s)))
                try:
                    resolved.relative_to(denied_abs)
                    return f"path under scope-denied root '{s}'"
                except ValueError:
                    continue
        return None

    def is_denied_relative(self, rel: Path, *, is_dir: bool = False) -> str | None:
        """Return denial reason if `rel` (relative to an allowed root) matches any secret/PII rule."""
        parts_lower = [p.lower() for p in rel.parts]
        rel_posix = "/".join(parts_lower)

        # Built-in PII prefixes (accounting scope explicitly authorizes client-ledger/client-portal)
        base_prefixes = (
            tuple(
                p for p in DENIED_REL_PREFIXES
                if not (self.scope_name == "accounting" and p.startswith(("client-ledger/", "client-portal/")))
            )
        )
        for pref in base_prefixes:
            if rel_posix == pref or rel_posix.startswith(pref + "/"):
                return f"path under restricted prefix '{pref}'"

        # Scope-configured denied subpaths and extra denied prefixes (relative paths)
        scope_rel_prefixes = tuple(
            str(p).strip().strip("/").lower()
            for p in (self.extra_denied_prefixes + self.denied_subpaths)
            if p and not str(p).strip().startswith(("/", "~"))
        )
        for pref in scope_rel_prefixes:
            if (
                rel_posix == pref
                or rel_posix.startswith(pref + "/")
                or f"/{pref}/" in f"/{rel_posix}/"
            ):
                return f"path under restricted subpath '{pref}'"

        # Check every directory component
        dir_parts = parts_lower if is_dir else parts_lower[:-1]
        for part in dir_parts:
            if part in DENIED_DIR_NAMES:
                return f"restricted directory '{part}'"

        # Also check final name against denied dir names when it's a directory or symlink to dir
        if parts_lower:
            leaf = parts_lower[-1]
            if is_dir and leaf in DENIED_DIR_NAMES:
                return f"restricted directory '{leaf}'"
            if not is_dir:
                for glob in DENIED_FILE_GLOBS:
                    if fnmatch.fnmatch(leaf, glob):
                        return f"restricted filename pattern '{glob}'"
                # Block dotfiles directly inside ~/.hermes or ~/.codex or ~/.claude except skills/memories
                if len(parts_lower) >= 2 and parts_lower[0] in (".hermes", ".codex", ".claude"):
                    sub = parts_lower[1]
                    if sub not in ("skills", "memories", "plugins", "rules", "docs"):
                        return f"restricted agent state path '{parts_lower[0]}/{sub}'"
        return None

    def check_path(self, raw_path: str | Path | None, *, cwd: str | Path | None = None,
                   allow_missing: bool = False) -> Path:
        """Resolve `raw_path` (resolving symlinks) and verify it is inside allowed_roots and not denied."""
        if not self.allow_reads or not self.allowed_roots:
            raise PolicyDenied(f"reads disabled by scope policy '{self.scope_name}'")

        if raw_path is None or str(raw_path).strip() == "":
            base = self.check_cwd(cwd)
            return base

        raw_str = str(raw_path).strip()
        if "\x00" in raw_str:
            raise PolicyDenied("null byte in path")

        expanded = os.path.expanduser(raw_str)
        p = Path(expanded)
        if not p.is_absolute():
            base = self.check_cwd(cwd)
            p = base / p

        resolved = Path(os.path.realpath(str(p)))
        root = self._matched_root(resolved)
        if root is None:
            raise PolicyDenied(f"path outside allowed workspace roots: {raw_str}")

        abs_reason = self._is_denied_absolute(resolved)
        if abs_reason:
            raise PolicyDenied(f"access denied ({abs_reason}): {raw_str}")

        if not allow_missing and not resolved.exists():
            raise FileNotFoundError(f"path not found: {raw_str}")

        rel = resolved.relative_to(root)
        is_dir = resolved.is_dir() if resolved.exists() else False
        reason = self.is_denied_relative(rel, is_dir=is_dir)
        if reason:
            raise PolicyDenied(f"access denied ({reason}): {raw_str}")
        return resolved

    def check_read_path(
        self,
        raw_path: str | Path | None,
        *,
        cwd: str | Path | None = None,
        allow_missing: bool = False,
    ) -> Path:
        """Strictly enforce scope read policy (`allow_reads`, `allowed_roots`, `denied_subpaths`, secrets)."""
        if not self.allow_reads or not self.allowed_roots:
            raise PolicyDenied(f"reads disabled by scope policy '{self.scope_name}'")
        return self.check_path(raw_path, cwd=cwd, allow_missing=allow_missing)

    def check_cwd(self, cwd: str | Path | None) -> Path:
        if not self.allow_reads or not self.allowed_roots:
            raise PolicyDenied(f"reads disabled by scope policy '{self.scope_name}'")
        if not cwd:
            return self.default_root()
        resolved = Path(os.path.realpath(os.path.expanduser(str(cwd).strip())))
        root = self._matched_root(resolved)
        if root is None or not resolved.is_dir():
            return self.default_root()
        if self._is_denied_absolute(resolved):
            return self.default_root()
        rel = resolved.relative_to(root)
        if self.is_denied_relative(rel, is_dir=True):
            return self.default_root()
        return resolved

    def rg_exclude_globs(self) -> list[str]:
        """Glob exclusions passed directly to ripgrep (defense-in-depth alongside post-filtering)."""
        globs: list[str] = []
        for d in sorted(DENIED_DIR_NAMES):
            globs.extend(["--glob", f"!**/{d}/**"])
        for pref in DENIED_REL_PREFIXES:
            if self.scope_name == "accounting" and pref.startswith(("client-ledger/", "client-portal/")):
                continue
            globs.extend(["--glob", f"!**/{pref}/**"])
        for raw in self.extra_denied_prefixes + self.denied_subpaths:
            s = str(raw).strip().strip("/")
            if s and not s.startswith(("/", "~")):
                globs.extend(["--glob", f"!**/{s}/**"])
        for g in DENIED_FILE_GLOBS:
            globs.extend(["--glob", f"!**/{g}"])
        return globs


BUILTIN_SCOPE_POLICIES: dict[str, dict[str, Any]] = {
    "code": {
        "allowed_roots": [str(Path.home())],
        "denied_subpaths": [
            "client-ledger",
            "client-portal",
            "va-claims-catalog",
            "veterans-pipeline",
            ".modesty/vault.enc",
            ".modesty/master.key",
        ],
        "allow_reads": True,
        "no_rsi_export": False,
        "encrypt_timelines": False,
    },
    "accounting": {
        "allowed_roots": [
            str(Path.home() / "client-ledger"),
            str(Path.home() / "client-portal"),
        ],
        "denied_subpaths": [
            ".modesty/vault.enc",
            ".modesty/master.key",
        ],
        "allow_reads": True,
        "no_rsi_export": True,
        "encrypt_timelines": True,
    },
    "fleet": {
        "allowed_roots": [
            str(Path.home() / "modesty"),
            str(Path.home() / ".hermes" / "skills"),
            str(Path.home() / ".hermes" / "memories"),
        ],
        "denied_subpaths": [
            "client-ledger",
            "client-portal",
            "va-claims-catalog",
            "veterans-pipeline",
            ".modesty/vault.enc",
            ".modesty/master.key",
        ],
        "allow_reads": True,
        "no_rsi_export": False,
        "encrypt_timelines": False,
    },
    "personal": {
        "allowed_roots": [str(Path.home())],
        "denied_subpaths": [
            "client-ledger",
            "client-portal",
            "va-claims-catalog",
            "veterans-pipeline",
            ".modesty/vault.enc",
            ".modesty/master.key",
        ],
        "allow_reads": True,
        "no_rsi_export": True,
        "encrypt_timelines": False,
    },
}


def load_scope_policy(
    scope: str | None,
    scopes_path: Path | None = None,
) -> tuple[TirPolicy, dict[str, Any]]:
    """Load compartment `TirPolicy` and metadata for `X-Basalt-Scope`.

    - When `scope` is None, empty, or `"default"`, returns the existing default `TirPolicy`.
    - Reads `~/.modesty/scopes.toml` (or explicit `scopes_path`) via `tomllib`, falling back
      to safe built-in defaults for `code`, `accounting`, `fleet`, and `personal`.
    - Unknown scope names FAIL CLOSED (`allowed_roots=()`, `allow_reads=False`, `no_rsi_export=True`).
    """
    if scope is None or str(scope).strip() == "" or str(scope).strip().lower() == "default":
        default_pol = TirPolicy()
        return default_pol, {
            "scope": "default",
            "allow_reads": True,
            "allowed_roots": [str(r) for r in default_pol.allowed_roots],
            "denied_subpaths": list(default_pol.denied_subpaths),
            "no_rsi_export": False,
            "encrypt_timelines": False,
            "source": "default",
        }

    scope_key = str(scope).strip().lower()
    env_path = os.environ.get("MODESTY_SCOPES_PATH", "").strip()
    cfg_path = (
        Path(scopes_path)
        if scopes_path is not None
        else (Path(env_path) if env_path else Path.home() / ".modesty" / "scopes.toml")
    )

    toml_cfg: dict[str, Any] | None = None
    source = "builtin"
    if cfg_path.exists():
        try:
            parsed = tomllib.loads(cfg_path.read_text(encoding="utf-8"))
        except Exception as exc:
            closed = TirPolicy(
                allowed_roots=(),
                denied_subpaths=(),
                allow_reads=False,
                no_rsi_export=True,
                scope_name=scope_key,
            )
            return closed, {
                "scope": scope_key,
                "allow_reads": False,
                "allowed_roots": [],
                "denied_subpaths": [],
                "no_rsi_export": True,
                "encrypt_timelines": True,
                "unknown_scope": True,
                "error": f"invalid scopes.toml: {exc}",
                "source": "fail_closed",
            }
        scopes_table = parsed.get("scopes") if isinstance(parsed.get("scopes"), dict) else None
        if scopes_table is not None and isinstance(scopes_table.get(scope_key), dict):
            toml_cfg = scopes_table[scope_key]
            source = str(cfg_path)
        elif isinstance(parsed.get(scope_key), dict):
            toml_cfg = parsed[scope_key]
            source = str(cfg_path)

    cfg = toml_cfg if toml_cfg is not None else BUILTIN_SCOPE_POLICIES.get(scope_key)
    if cfg is None:
        # Unknown scope MUST fail closed!
        closed = TirPolicy(
            allowed_roots=(),
            denied_subpaths=(),
            allow_reads=False,
            no_rsi_export=True,
            scope_name=scope_key,
        )
        return closed, {
            "scope": scope_key,
            "allow_reads": False,
            "allowed_roots": [],
            "denied_subpaths": [],
            "no_rsi_export": True,
            "encrypt_timelines": True,
            "unknown_scope": True,
            "source": "fail_closed",
        }

    allow_reads = bool(cfg.get("allow_reads", True))
    raw_roots = cfg.get("allowed_roots") or ()
    resolved_roots = tuple(
        Path(os.path.realpath(os.path.expanduser(str(r))))
        for r in raw_roots
        if str(r).strip()
    )
    if not allow_reads or not resolved_roots:
        allow_reads = False
        resolved_roots = ()

    raw_denied = list(cfg.get("denied_subpaths") or ()) + list(cfg.get("denied_prefixes") or ())
    denied_subpaths = tuple(str(p).strip() for p in raw_denied if str(p).strip())
    no_rsi_export = bool(cfg.get("no_rsi_export", scope_key in ("accounting", "personal")))
    encrypt_timelines = bool(cfg.get("encrypt_timelines", scope_key == "accounting"))

    pol = TirPolicy(
        allowed_roots=resolved_roots,
        denied_subpaths=denied_subpaths,
        allow_reads=allow_reads,
        no_rsi_export=no_rsi_export,
        scope_name=scope_key,
    )
    meta = {
        "scope": scope_key,
        "allow_reads": allow_reads,
        "allowed_roots": [str(r) for r in resolved_roots],
        "denied_subpaths": list(denied_subpaths),
        "no_rsi_export": no_rsi_export,
        "encrypt_timelines": encrypt_timelines,
        "source": source,
    }
    return pol, meta


def _parse_pipe_filter(stage2_cmd: str) -> dict[str, Any] | None:
    """Parse a strictly read-only stage-2 pipe filter (head/tail/wc/sort/uniq/grep) executed in pure Python."""
    try:
        toks = shlex.split(stage2_cmd.strip(), posix=True)
    except ValueError:
        return None
    if not toks:
        return None
    b = os.path.basename(toks[0])
    args = toks[1:]
    if b in ("head", "tail"):
        n = 40
        i = 0
        while i < len(args):
            a = args[i]
            if a in ("-n", "--lines") and i + 1 < len(args) and args[i + 1].isdigit():
                n = min(200, int(args[i + 1]))
                i += 2
            elif a.startswith("-n") and a[2:].isdigit():
                n = min(200, int(a[2:]))
                i += 1
            elif a.startswith("-") and a[1:].isdigit():
                n = min(200, int(a[1:]))
                i += 1
            else:
                return None
        return {"op": b, "n": n}
    if b == "wc":
        if not args or all(a in ("-l", "-w", "-c", "-m") for a in args):
            return {"op": "wc", "flags": args or ["-l", "-w", "-c"]}
        return None
    if b == "sort":
        if all(a in ("-r", "-u", "-f", "-n") for a in args):
            return {
                "op": "sort",
                "reverse": "-r" in args,
                "unique": "-u" in args,
                "ignore_case": "-f" in args,
                "numeric": "-n" in args,
            }
        return None
    if b == "uniq":
        if all(a in ("-c", "-i") for a in args):
            return {"op": "uniq", "count": "-c" in args, "ignore_case": "-i" in args}
        return None
    if b in ("grep", "rg"):
        if any(a in FORBIDDEN_GREP_FLAGS or a.startswith("--pre=") for a in args):
            return None
        ignore_case = False
        invert = False
        pos = []
        for a in args:
            if a in ("-i", "--ignore-case"):
                ignore_case = True
            elif a in ("-v", "--invert-match"):
                invert = True
            elif a in ("-E", "-F", "-n", "-H", "--color=never"):
                continue
            elif a.startswith("-"):
                return None
            else:
                pos.append(a)
        if len(pos) != 1:
            return None
        return {"op": "grep", "pattern": pos[0], "ignore_case": ignore_case, "invert": invert}
    return None


def _split_pipe_outside_quotes(cmd: str) -> list[str]:
    """Split a command on unquoted '|' characters, respecting single/double quotes and backslash escapes."""
    parts: list[str] = []
    buf: list[str] = []
    in_squote = False
    in_dquote = False
    escaped = False
    for ch in cmd:
        if escaped:
            buf.append(ch)
            escaped = False
            continue
        if ch == "\\" and not in_squote:
            buf.append(ch)
            escaped = True
            continue
        if ch == "'" and not in_dquote:
            in_squote = not in_squote
            buf.append(ch)
            continue
        if ch == '"' and not in_squote:
            in_dquote = not in_dquote
            buf.append(ch)
            continue
        if ch == "|" and not in_squote and not in_dquote:
            parts.append("".join(buf))
            buf = []
            continue
        buf.append(ch)
    parts.append("".join(buf))
    return parts


def classify_readonly_terminal(command: str, cwd: str | None, policy: TirPolicy) -> dict[str, Any] | None:
    """Classify a Hermes `terminal` command into a structured Tier 1 worker request if strictly read-only.

    Supports single commands AND strictly allowlisted 2-stage read-only pipes (executed in pure Python
    inside `tir_worker` — zero shell!). Returns `None` for any mutation, chain, redirect, subshell,
    unknown binary, or policy-denied path so it passes straight through to Hermes.
    """
    if not policy.allow_reads or not policy.allowed_roots:
        return None
    if not command or not isinstance(command, str):
        return None
    cmd = command.strip()
    if not cmd or len(cmd) > 1000:
        return None
    if _SHELL_META_RE.search(cmd):
        return None

    pipe_filter: dict[str, Any] | None = None
    parts = _split_pipe_outside_quotes(cmd)
    if len(parts) > 2:
        return None
    if len(parts) == 2:
        pipe_filter = _parse_pipe_filter(parts[1])
        if pipe_filter is None:
            return None
        cmd = parts[0].strip()
        if not cmd:
            return None

    try:
        tokens = shlex.split(cmd, posix=True)
    except ValueError:
        return None
    if not tokens:
        return None

    def _wrap(rpc: dict[str, Any] | None) -> dict[str, Any] | None:
        if rpc is None:
            return None
        if pipe_filter is not None:
            rpc["params"] = dict(rpc.get("params") or {}, pipe_filter=pipe_filter)
        return rpc

    bin_name = os.path.basename(tokens[0])
    args = tokens[1:]

    def _safe_path_or_none(p: str) -> str | None:
        try:
            return str(policy.check_path(p, cwd=cwd))
        except (PolicyDenied, FileNotFoundError, OSError):
            return None

    if bin_name == "ls":
        paths = [a for a in args if not a.startswith("-")]
        if len(paths) > 1:
            return None
        target = _safe_path_or_none(paths[0]) if paths else str(policy.check_cwd(cwd))
        if target is None:
            return None
        show_hidden = any(a.startswith("-") and ("a" in a[1:] or a == "--all") for a in args)
        return _wrap({"method": "fs_inspect", "params": {"op": "ls", "path": target, "show_hidden": show_hidden}})

    if bin_name in ("cat", "head", "tail", "wc"):
        n_lines: int | None = None
        paths: list[str] = []
        i = 0
        while i < len(args):
            a = args[i]
            if a in ("-n", "--lines") and i + 1 < len(args) and args[i + 1].isdigit():
                n_lines = int(args[i + 1])
                i += 2
                continue
            if a.startswith("-n") and a[2:].isdigit():
                n_lines = int(a[2:])
                i += 1
                continue
            if bin_name == "wc" and a in ("-l", "-w", "-c", "-m"):
                i += 1
                continue
            if a.startswith("-"):
                return None
            paths.append(a)
            i += 1
        if len(paths) != 1:
            return None
        target = _safe_path_or_none(paths[0])
        if target is None:
            return None
        if bin_name == "wc":
            return _wrap({"method": "fs_inspect", "params": {"op": "stat", "path": target}})
        if bin_name == "head":
            end = min(policy.max_read_lines, n_lines or 40)
            return _wrap({"method": "fs_inspect", "params": {"op": "read_lines", "path": target, "start_line": 1, "end_line": end}})
        if bin_name == "tail":
            count = min(policy.max_read_lines, n_lines or 40)
            return _wrap({"method": "fs_inspect", "params": {"op": "read_lines", "path": target, "tail_lines": count}})
        return _wrap({"method": "fs_inspect", "params": {"op": "read_lines", "path": target, "start_line": 1, "end_line": policy.max_read_lines}})

    if bin_name in ("rg", "grep"):
        if any(a in FORBIDDEN_GREP_FLAGS or a.startswith("--pre=") for a in args):
            return None
        ignore_case = False
        fixed = False
        globs: list[str] = []
        positional: list[str] = []
        i = 0
        while i < len(args):
            a = args[i]
            if a in ("-i", "--ignore-case"):
                ignore_case = True
            elif a in ("-F", "--fixed-strings"):
                fixed = True
            elif a in ("-n", "-r", "-R", "-rn", "-nr", "-in", "-ni", "-rni", "-rin", "-nri", "-H", "--line-number", "--no-heading"):
                if "i" in a[1:]:
                    ignore_case = True
            elif a in ("-g", "--glob", "--include") and i + 1 < len(args):
                globs.append(args[i + 1])
                i += 2
                continue
            elif a.startswith("-"):
                return None
            else:
                positional.append(a)
            i += 1
        if not positional or len(positional) > 2:
            return None
        pattern = positional[0]
        target = _safe_path_or_none(positional[1]) if len(positional) == 2 else str(policy.check_cwd(cwd))
        if target is None:
            return None
        return _wrap({
            "method": "fs_inspect",
            "params": {
                "op": "rg",
                "path": target,
                "pattern": pattern,
                "ignore_case": ignore_case,
                "fixed_strings": fixed,
                "glob": globs[0] if globs else None,
            },
        })

    if bin_name == "find":
        if any(a in FORBIDDEN_FIND_FLAGS for a in args):
            return None
        target_arg = None
        name_glob = None
        max_depth = 4
        i = 0
        if args and not args[0].startswith("-"):
            target_arg = args[0]
            i = 1
        find_type: str | None = None
        while i < len(args):
            a = args[i]
            if a in ("-name", "-iname") and i + 1 < len(args):
                name_glob = args[i + 1]
                i += 2
                continue
            if a == "-maxdepth" and i + 1 < len(args) and args[i + 1].isdigit():
                max_depth = min(8, int(args[i + 1]))
                i += 2
                continue
            if a in ("-type",) and i + 1 < len(args) and args[i + 1] in ("f", "d"):
                find_type = args[i + 1]
                i += 2
                continue
            return None
        target = _safe_path_or_none(target_arg) if target_arg else str(policy.check_cwd(cwd))
        if target is None:
            return None
        find_params: dict[str, Any] = {"op": "find", "path": target, "glob": name_glob or "*", "max_depth": max_depth}
        if find_type is not None:
            find_params["file_type"] = find_type
        return _wrap({
            "method": "fs_inspect",
            "params": find_params,
        })

    if bin_name == "git":
        if not args or any(a in ("-c", "--config-env", "--exec-path", "--git-dir", "--work-tree") for a in args):
            return None
        repo_dir = str(policy.check_cwd(cwd))
        idx = 0
        if args[0] == "-C" and len(args) >= 3:
            target = _safe_path_or_none(args[1])
            if target is None:
                return None
            repo_dir = target
            idx = 2
        if idx >= len(args):
            return None
        sub = args[idx]
        if sub not in ALLOWED_GIT_SUBCMDS:
            return None
        rest = args[idx + 1:]
        if sub == "status":
            return _wrap({"method": "sys_probe", "params": {"probe": "git_status", "target": repo_dir}})
        if sub == "branch":
            # Only read-only branch listing / --show-current (never create/delete/rename!)
            if all(r in ("--show-current", "-a", "--all", "-r", "--list", "-v", "-vv") for r in rest):
                return _wrap({"method": "sys_probe", "params": {"probe": "git_branch", "target": repo_dir, "show_current": "--show-current" in rest}})
            return None
        if sub == "rev-parse":
            if rest in (["--abbrev-ref", "HEAD"], ["HEAD"], ["--short", "HEAD"]):
                return _wrap({"method": "sys_probe", "params": {"probe": "git_branch", "target": repo_dir, "show_current": True}})
            return None
        if sub == "show":
            if any(r.startswith("--output") or r.startswith("--ext-diff") for r in rest):
                return None
            revs = [r for r in rest if not r.startswith("-")]
            rev = revs[0] if revs else "HEAD"
            if len(revs) > 1 or not GIT_REV_RE.match(rev):
                return None
            return _wrap({"method": "sys_probe", "params": {"probe": "git_show", "target": repo_dir, "rev": rev, "stat_only": "--stat" in rest}})
        if sub == "log":
            n = 15
            for j, tok in enumerate(rest):
                if tok == "-n" and j + 1 < len(rest) and rest[j + 1].isdigit():
                    n = min(30, int(rest[j + 1]))
                elif tok.startswith("-") and tok[1:].isdigit():
                    n = min(30, int(tok[1:]))
            return _wrap({"method": "sys_probe", "params": {"probe": "git_log", "target": repo_dir, "lines": n}})
        if sub == "diff":
            if any(r.startswith("--output") or r.startswith("--ext-diff") for r in rest):
                return None
            stat_only = "--stat" in rest
            return _wrap({"method": "sys_probe", "params": {"probe": "git_diff", "target": repo_dir, "stat_only": stat_only}})
        return None

    if bin_name == "systemctl":
        user_mode = "--user" in args
        clean = [a for a in args if a not in ("--user", "--no-pager", "-l", "--full")]
        if len(clean) == 2 and clean[0] in ("status", "is-active") and UNIT_NAME_RE.match(clean[1]):
            return _wrap({
                "method": "sys_probe",
                "params": {"probe": "systemctl_status", "target": clean[1], "user": user_mode},
            })
        return None

    if bin_name == "journalctl":
        user_mode = "--user" in args
        unit = None
        n = 40
        i = 0
        while i < len(args):
            a = args[i]
            if a in ("--user", "--no-pager", "-e"):
                i += 1
            elif a in ("-u", "--unit") and i + 1 < len(args):
                unit = args[i + 1]
                i += 2
            elif a in ("-n", "--lines") and i + 1 < len(args) and args[i + 1].isdigit():
                n = min(80, int(args[i + 1]))
                i += 2
            else:
                return None
        if unit and UNIT_NAME_RE.match(unit):
            return _wrap({
                "method": "sys_probe",
                "params": {"probe": "journalctl_tail", "target": unit, "user": user_mode, "lines": n},
            })
        return None

    if bin_name == "nvidia-smi" and not args:
        return _wrap({"method": "sys_probe", "params": {"probe": "nvidia_smi"}})

    if bin_name == "df" and all(a in ("-h", "-T", "--human-readable") for a in args):
        return _wrap({"method": "sys_probe", "params": {"probe": "df"}})

    if bin_name == "free" and all(a in ("-h", "-m", "-g") for a in args):
        return _wrap({"method": "sys_probe", "params": {"probe": "free"}})

    return None
