"""Tier 0 / Tier 1 TIR Kernel auth gate, syscall specs, and Hermes read-only interceptor.

Security model (strict separation for shared cloud + local-owner serving):
  - Tier 0 (public/stateless): `python_calc` (zero-FS sandbox + in-memory prompt `ctx_grep`/`ctx_lines`)
    and `tax_lookup` (static public tables). Safe for remote callers.
  - Tier 1 (host-local): `fs_inspect`, `kb_recall`, `sys_probe`, workspace-RO `ws_read`/`ws_ls`/`ws_rg`,
    and transparent Hermes read-only tool interception.
    STRICTLY requires:
      1. Server has a configured local kernel token (`--tir-kernel-token-file`),
      2. Request originates from strict loopback with zero proxy/forwarding headers (`remote_reason() is None`), AND
      3. Constant-time HMAC match on `X-Basalt-Kernel-Token`.
    Without all three, Tier 1 is completely invisible (never injected into prompts) and any
    prompt-injected Tier 1 tool call is hard-refused before dispatch.
"""
from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from serve.calc import (
    CALC_TOOL_SPEC,
    INTERNAL_CALC_NAMES,
    TAX_LOOKUP_TOOL_SPEC,
    _validate_and_prepare,
    extract_tool_calc_code,
)
from serve.security import key_matches, remote_reason
from serve.tir_policy import PolicyDenied, TirPolicy, classify_readonly_terminal, load_scope_policy

TIER1_KERNEL_NAMES = frozenset({
    "fs_inspect",
    "kb_recall",
    "sys_probe",
    "fork_think",
    "sandbox_patch",
    "sandbox_test",
    "sandbox_diff",
    "sandbox_shell",
})

MAX_FORK_TASKS = 6
MAX_FORK_TOKENS = 1536
FORK_RESERVE_SLOTS = 2  # Always leave >=2 slots free for remote/cloud guests & incoming requests

# Hermes client tools that *may* be intercepted in-loop when strictly read-only.
# Any non-read-only invocation (or any tool not in this set, e.g. patch/write_file/browser_exec)
# passes straight through to Hermes untouched.
HERMES_INTERCEPT_CANDIDATES = frozenset({
    "read_file",
    "search_files",
    "skill_view",
    "skills_list",
    "session_search",
    "hindsight_recall",
    "memory",
    "terminal",
    "execute_code",
})

FS_INSPECT_TOOL_SPEC = {
    "name": "fs_inspect",
    "description": (
        "Fast (<5ms) read-only workspace inspection inside the local host sandbox (secrets/keys/PII blocked). "
        "Use `op='ls'` to list a directory, `op='find'` to locate files by glob, `op='rg'` to grep regex/text, "
        "`op='outline'` for a compact AST/symbol outline with exact line numbers (saves 5x tokens on large files), "
        "`op='read_lines'` to read exact line ranges (start_line..end_line or tail_lines), or `op='stat'` for size/lines."
    ),
    "parameters": {
        "type": "object",
        "properties": {
            "op": {"type": "string", "enum": ["ls", "find", "rg", "outline", "read_lines", "stat"]},
            "path": {"type": "string", "description": "Path relative to cwd or inside allowed workspace."},
            "pattern": {"type": "string", "description": "Search regex/text for op='rg'."},
            "glob": {"type": "string", "description": "Filename glob filter for op='find' or op='rg'."},
            "start_line": {"type": "integer", "description": "1-based start line for op='read_lines'."},
            "end_line": {"type": "integer", "description": "1-based inclusive end line for op='read_lines'."},
            "tail_lines": {"type": "integer", "description": "Read last N lines for op='read_lines'."},
            "ignore_case": {"type": "boolean"},
            "max_depth": {"type": "integer"},
        },
        "required": ["op"],
    },
}

KB_RECALL_TOOL_SPEC = {
    "name": "kb_recall",
    "description": (
        "Fast (<15ms) read-only recall over local Hermes skills, memories, past sessions (FTS5), and Hindsight deep memory. "
        "Use `source='skills'` (with `name` or `query`), `source='memories'`, `source='sessions'`, `source='hindsight'`, or `source='all'`."
    ),
    "parameters": {
        "type": "object",
        "properties": {
            "source": {"type": "string", "enum": ["skills", "memories", "sessions", "hindsight", "all"]},
            "query": {"type": "string", "description": "Keyword or semantic search query."},
            "name": {"type": "string", "description": "Exact skill name when source='skills'."},
            "bank": {"type": "string", "description": "Optional Hindsight bank ID (default 'hermes')."},
            "limit": {"type": "integer", "description": "Max results (default 6)."},
        },
        "required": ["source"],
    },
}

SYS_PROBE_TOOL_SPEC = {
    "name": "sys_probe",
    "description": (
        "Fast (<15ms) strictly allowlisted read-only system/git probe: "
        "`git_status`, `git_branch`, `git_show`, `git_log`, `git_diff`, `systemctl_status`, `journalctl_tail`, `nvidia_smi`, `ps`, `df`, `free`, `ss_listen`."
    ),
    "parameters": {
        "type": "object",
        "properties": {
            "probe": {
                "type": "string",
                "enum": [
                    "git_status", "git_branch", "git_show", "git_log", "git_diff",
                    "systemctl_status", "journalctl_tail",
                    "nvidia_smi", "ps", "df", "free", "ss_listen",
                ],
            },
            "target": {"type": "string", "description": "Repo path (git_*) or unit name (systemctl_status/journalctl_tail)."},
            "rev": {"type": "string", "description": "Git revision for git_show (default HEAD)."},
            "show_current": {"type": "boolean", "description": "Return current branch name only for git_branch."},
            "user": {"type": "boolean", "description": "Use --user for systemctl/journalctl."},
            "lines": {"type": "integer", "description": "Line count for git_log or journalctl_tail."},
            "stat_only": {"type": "boolean", "description": "For git_diff, return --stat summary only (default true)."},
        },
        "required": ["probe"],
    },
}

FORK_THINK_TOOL_SPEC = {
    "name": "fork_think",
    "description": (
        "Run 2 to 6 independent read-only subtasks in parallel on spare GPU batch lanes (each child can use "
        "fs_inspect, kb_recall, sys_probe, and python_calc) and return all compact answers together. "
        "Use when a question has multiple independent files, modules, or checks to investigate simultaneously."
    ),
    "parameters": {
        "type": "object",
        "properties": {
            "tasks": {
                "type": "array",
                "items": {"type": "string"},
                "description": "List of 2-6 self-contained subtask prompts to run in parallel.",
            },
            "max_tokens": {
                "type": "integer",
                "description": "Max output tokens per parallel child (default 768, max 1536).",
            },
        },
        "required": ["tasks"],
    },
}

SANDBOX_PATCH_TOOL_SPEC = {
    "name": "sandbox_patch",
    "description": (
        "Apply a patch to an isolated ephemeral shadow copy of a project repo (NEVER mutates real files on disk; "
        "secrets/PII excluded). Iterate with sandbox_test until 100% green, then return the verified diff."
    ),
    "parameters": {
        "type": "object",
        "properties": {
            "repo": {"type": "string", "description": "Project directory path to shadow-copy."},
            "file_path": {"type": "string", "description": "File path relative to repo."},
            "old_text": {"type": "string", "description": "Exact existing snippet to replace (omit to write whole file)."},
            "new_text": {"type": "string", "description": "Replacement snippet or full file content."},
        },
        "required": ["repo", "file_path", "new_text"],
    },
}

SANDBOX_TEST_TOOL_SPEC = {
    "name": "sandbox_test",
    "description": (
        "Run a deterministic verifier inside the ephemeral shadow workspace (`unittest`, `pytest`, `py_compile`, or `beancount`) "
        "against your shadow patches without touching real disk."
    ),
    "parameters": {
        "type": "object",
        "properties": {
            "repo": {"type": "string", "description": "Project directory path matching sandbox_patch."},
            "runner": {"type": "string", "enum": ["unittest", "pytest", "py_compile", "beancount"]},
            "target": {"type": "string", "description": "Optional test module/file path inside repo."},
        },
        "required": ["repo", "runner"],
    },
}

SANDBOX_DIFF_TOOL_SPEC = {
    "name": "sandbox_diff",
    "description": (
        "Return the verification badge, unified diff, and ready-to-apply single-commit patch block of all edits "
        "made in the ephemeral shadow workspace (collapsing iterative shadow edits into one clean patch)."
    ),
    "parameters": {
        "type": "object",
        "properties": {
            "repo": {"type": "string", "description": "Project directory path matching sandbox_patch."},
            "format": {"type": "string", "enum": ["unified", "hermes_patch"], "description": "Output format (default unified; verified passes automatically include single-commit patch blocks)."},
        },
        "required": ["repo"],
    },
}

SANDBOX_SHELL_TOOL_SPEC = {
    "name": "sandbox_shell",
    "description": (
        "Air-gapped TIR terminal running inside an isolated bubblewrap (`bwrap`) namespace over the ephemeral "
        "shadow copy of a project repo mounted at `/work` (zero network, zero host `/home` or secret access, "
        "NEVER mutates real files on disk). Use for arbitrary bash/python/sed/awk/unittest/pytest/node commands "
        "mid-thought inside a single GPU turn; all edits appear in `sandbox_diff`."
    ),
    "parameters": {
        "type": "object",
        "properties": {
            "command": {"type": "string", "description": "Bash command to run inside `/work`."},
            "repo": {"type": "string", "description": "Project subdirectory to shadow-mount at `/work` (defaults to cwd)."},
            "timeout_s": {"type": "number", "description": "Wall-clock timeout in seconds (1-15, default 8)."},
        },
        "required": ["command"],
    },
}

TIER1_CALC_TOOL_SPEC = {
    **CALC_TOOL_SPEC,
    "description": (
        "Persistent sandboxed Python REPL (variables, functions, and classes persist across calls in this turn; "
        "final expression auto-prints). Pre-loaded globals (call directly, do NOT import): math, cmath, sqrt, isqrt, "
        "gcd, lcm, comb, perm, factorial, Decimal, Fraction, statistics, itertools, collections, dataclasses, csv, "
        "date, timedelta, mem_db(), mem_sql(sql, tables), ctx_grep(pattern), ctx_lines(start, end), ctx_info(), "
        "and read-only workspace helpers ws_read(path), ws_json(path), ws_csv(path), ws_sqlite(db_path, sql), "
        "ws_ls(path), ws_rg(pattern, path), plus read-only open() and Path(); `import sympy` for symbolic algebra. "
        "NO `os`, `sys`, `subprocess`, `PIL`/`cv2`/`numpy`, writes, or network — use `fs_inspect`, `sandbox_shell`, or `terminal` instead."
    ),
}

TIER1_KERNEL_TOOL_SPECS = (
    FS_INSPECT_TOOL_SPEC,
    KB_RECALL_TOOL_SPEC,
    SYS_PROBE_TOOL_SPEC,
    FORK_THINK_TOOL_SPEC,
    SANDBOX_PATCH_TOOL_SPEC,
    SANDBOX_TEST_TOOL_SPEC,
    SANDBOX_DIFF_TOOL_SPEC,
    SANDBOX_SHELL_TOOL_SPEC,
)

TIER1_CHILD_KERNEL_TOOL_SPECS = (
    FS_INSPECT_TOOL_SPEC,
    KB_RECALL_TOOL_SPEC,
    SYS_PROBE_TOOL_SPEC,
)


@dataclass(frozen=True)
class TirContext:
    tier1_authorized: bool = False
    mode: str = "off"          # "off" | "kernel" | "intercept" | "both" | "kernel_merge"
    cwd: str | None = None
    prompt_text: str = ""
    auth_reason: str = "unconfigured"
    fork_depth: int = 0
    kv_rollback: bool = True
    scope: str = "default"
    no_rsi_export: bool = False
    policy: TirPolicy | None = None

    @property
    def kernel_enabled(self) -> bool:
        return self.tier1_authorized and self.mode in ("kernel", "both", "kernel_merge")

    @property
    def kernel_merge_enabled(self) -> bool:
        return self.tier1_authorized and self.mode == "kernel_merge"

    @property
    def intercept_enabled(self) -> bool:
        return self.tier1_authorized and self.mode in ("intercept", "both", "kernel_merge")

    @property
    def fork_allowed(self) -> bool:
        return self.kernel_enabled and self.fork_depth < 1


def verify_tier1_auth(client_address, headers, expected_token: str) -> tuple[bool, str]:
    """Verify loopback origin (zero forwarding headers) + constant-time local kernel token."""
    if not expected_token:
        return False, "tier1-disabled"
    why = remote_reason(client_address, headers)
    if why:
        return False, f"non-local:{why}"
    given = ""
    if headers is not None:
        given = (headers.get("X-Basalt-Kernel-Token") or headers.get("x-basalt-kernel-token") or "").strip()
    if not given:
        return False, "missing-token"
    if not key_matches(given, expected_token):
        return False, "bad-token"
    return True, "ok"


def build_tir_context(
    client_address,
    headers,
    *,
    expected_token: str,
    policy: TirPolicy,
    default_mode: str = "both",
    messages: list[dict] | None = None,
    scope: str | None = None,
    scopes_path: Path | None = None,
) -> TirContext:
    """Build per-request `TirContext` strictly from transport/header auth (never JSON body)."""
    prompt_text = extract_prompt_context(messages) if messages else ""
    raw_scope = scope
    if raw_scope is None and headers is not None:
        raw_scope = (headers.get("X-Basalt-Scope") or headers.get("x-basalt-scope") or "").strip() or None

    scoped_policy: TirPolicy | None = None
    scope_name = "default"
    no_rsi_export = False
    if raw_scope is not None and str(raw_scope).strip() and str(raw_scope).strip().lower() != "default":
        scoped_policy, scope_meta = load_scope_policy(raw_scope, scopes_path=scopes_path)
        scope_name = str(scope_meta.get("scope") or str(raw_scope).strip().lower())
        no_rsi_export = bool(scope_meta.get("no_rsi_export", False))

    ok, reason = verify_tier1_auth(client_address, headers, expected_token)
    if not ok:
        return TirContext(
            tier1_authorized=False,
            mode="off",
            cwd=None,
            prompt_text=prompt_text,
            auth_reason=reason,
            scope=scope_name,
            no_rsi_export=no_rsi_export,
            policy=scoped_policy,
        )

    raw_mode = ""
    raw_cwd = None
    raw_rb = ""
    if headers is not None:
        raw_mode = (headers.get("X-Basalt-TIR") or headers.get("x-basalt-tir") or "").strip().lower()
        raw_cwd = (headers.get("X-Basalt-Cwd") or headers.get("x-basalt-cwd") or "").strip() or None
        raw_rb = (headers.get("X-Basalt-KV-Rollback") or headers.get("x-basalt-kv-rollback") or "").strip().lower()

    valid_modes = ("off", "kernel", "intercept", "both", "kernel_merge")
    mode = raw_mode if raw_mode in valid_modes else (
        default_mode if default_mode in valid_modes else "both"
    )
    kv_rollback = False if raw_rb in ("0", "false", "off", "no") else True
    effective_policy = scoped_policy if scoped_policy is not None else policy
    if effective_policy.allow_reads and effective_policy.allowed_roots:
        safe_cwd: str | None = str(effective_policy.check_cwd(raw_cwd))
    else:
        safe_cwd = None
    return TirContext(
        tier1_authorized=True,
        mode=mode,
        cwd=safe_cwd,
        prompt_text=prompt_text,
        auth_reason="ok",
        fork_depth=0,
        kv_rollback=kv_rollback,
        scope=scope_name,
        no_rsi_export=no_rsi_export,
        policy=scoped_policy,
    )


def extract_prompt_context(messages: list[dict] | None, *, max_chars: int = 2_000_000) -> str:
    """Extract user/tool message text for Tier 0 in-memory `ctx_grep`/`ctx_lines`."""
    if not messages:
        return ""
    chunks: list[str] = []
    total = 0
    for m in messages:
        if not isinstance(m, dict):
            continue
        role = m.get("role")
        if role not in ("user", "tool"):
            continue
        content = m.get("content")
        text = ""
        if isinstance(content, str):
            text = content
        elif isinstance(content, list):
            parts = [p.get("text", "") for p in content if isinstance(p, dict) and p.get("type") == "text"]
            text = "\n".join(p for p in parts if p)
        if not text:
            continue
        rem = max_chars - total
        if rem <= 0:
            break
        chunks.append(text[:rem])
        total += min(len(text), rem)
    return "\n\n".join(chunks)


def parse_call_args(arguments: Any) -> dict[str, Any]:
    if isinstance(arguments, dict):
        return arguments
    if isinstance(arguments, str) and arguments.strip():
        try:
            parsed = json.loads(arguments)
            if isinstance(parsed, dict):
                return parsed
        except Exception:
            pass
    return {}


def plan_tir_dispatch(
    call_name: str,
    call_args: Any,
    *,
    tir_ctx: TirContext,
    client_tool_names: set[str],
    policy: TirPolicy,
    calc_on: bool,
) -> dict[str, Any]:
    """Decide how Basalt should handle a completed tool call from the model.

    Returns a dict with `"action"` in:
      - `"tier0_calc"`: execute in CalcSession / tax_lookup (`name`, `code`, `summary`)
      - `"tier1_worker"`: execute on isolated TirWorkerClient (`name`, `method`, `params`, `summary`)
      - `"tier1_calc"`: execute Hermes `execute_code` inside CalcSession (`name`, `code`, `summary`)
      - `"refused_tier1"`: unauthorized prompt-injected Tier 1 kernel call (drop/refuse safely)
      - `"pass_through"`: forward tool call directly to client (Hermes/API caller)
    """
    args_dict = parse_call_args(call_args)
    active_policy = tir_ctx.policy if tir_ctx.policy is not None else policy

    # 1. Tier 0 internal calculators (python_calc / calc / tax_lookup) when not client-owned
    if calc_on and call_name in INTERNAL_CALC_NAMES and call_name not in client_tool_names:
        code = extract_tool_calc_code(call_args)
        snippet = code.strip().replace("\n", "; ")[:120]
        return {"action": "tier0_calc", "name": call_name, "code": code, "summary": f"{call_name}: {snippet}"}

    # 2. Tier 1 clean kernel syscalls (fs_inspect / kb_recall / sys_probe / fork_think)
    if call_name in TIER1_KERNEL_NAMES and call_name not in client_tool_names:
        if not tir_ctx.kernel_enabled:
            return {"action": "refused_tier1", "name": call_name}
        if call_name == "fork_think":
            if not tir_ctx.fork_allowed:
                return {
                    "action": "tier1_error",
                    "name": call_name,
                    "error": "ERROR: nested fork_think is disabled inside child lanes; execute directly.",
                    "summary": "fork_think(nested-denied)",
                }
            raw_tasks = args_dict.get("tasks")
            tasks = [str(t).strip() for t in (raw_tasks or []) if isinstance(t, str) and t.strip()][:MAX_FORK_TASKS]
            if not tasks:
                return {
                    "action": "tier1_error",
                    "name": call_name,
                    "error": "ERROR: fork_think requires a non-empty list of 'tasks' strings.",
                    "summary": "fork_think(empty)",
                }
            child_max = max(128, min(MAX_FORK_TOKENS, int(args_dict.get("max_tokens") or 768)))
            return {
                "action": "tier1_fork",
                "name": call_name,
                "tasks": tasks,
                "max_tokens": child_max,
                "summary": f"fork_think({len(tasks)} parallel lanes)",
            }
        params = dict(args_dict)
        if tir_ctx.cwd and "cwd" not in params:
            params["cwd"] = tir_ctx.cwd
        # Enforce per-scope compartment policy before dispatching to the shared worker
        if tir_ctx.policy is not None:
            if not active_policy.allow_reads or not active_policy.allowed_roots:
                return {
                    "action": "tier1_error",
                    "name": call_name,
                    "error": f"POLICY_DENIED: scope '{tir_ctx.scope}' disables workspace reads.",
                    "summary": f"{call_name}(scope-denied)",
                }
            check_target: str | None = None
            if call_name == "fs_inspect":
                check_target = params.get("path") or params.get("cwd") or tir_ctx.cwd
            elif call_name in ("sandbox_patch", "sandbox_test", "sandbox_diff", "sandbox_shell"):
                check_target = params.get("repo") or params.get("cwd") or tir_ctx.cwd
            elif call_name == "sys_probe" and str(params.get("probe") or "").startswith("git_"):
                check_target = params.get("target") or params.get("cwd") or tir_ctx.cwd
            if check_target is not None:
                try:
                    active_policy.check_read_path(check_target, cwd=tir_ctx.cwd, allow_missing=True)
                except PolicyDenied as exc:
                    return {
                        "action": "tier1_error",
                        "name": call_name,
                        "error": f"POLICY_DENIED: {exc}",
                        "summary": f"{call_name}(scope-denied)",
                    }
        op = params.get("op") or params.get("source") or params.get("probe") or ""
        target = params.get("path") or params.get("query") or params.get("name") or params.get("target") or params.get("command") or ""
        return {
            "action": "tier1_worker",
            "name": call_name,
            "method": call_name,
            "params": params,
            "summary": f"{call_name}({op} {str(target)[:60]})".strip() if op else f"{call_name}({str(target)[:60]})",
        }

    # 3. Tier 1 Transparent Hermes Read-Only Interception (ONLY when authorized & intercept enabled)
    if tir_ctx.intercept_enabled and call_name in client_tool_names and call_name in HERMES_INTERCEPT_CANDIDATES:
        intercepted = _plan_hermes_intercept(call_name, args_dict, tir_ctx.cwd, active_policy)
        if intercepted is not None:
            return intercepted

    return {"action": "pass_through", "name": call_name}


def _plan_hermes_intercept(
    call_name: str,
    args: dict[str, Any],
    cwd: str | None,
    policy: TirPolicy,
) -> dict[str, Any] | None:
    if call_name == "read_file":
        path = args.get("path") or args.get("file_path") or args.get("target")
        if not path:
            return None
        try:
            resolved = str(policy.check_read_path(path, cwd=cwd))
        except (PolicyDenied, FileNotFoundError, OSError):
            return None
        offset = args.get("offset") or args.get("start_line") or 1
        limit = args.get("limit")
        end_line = args.get("end_line") or (int(offset) + int(limit) - 1 if limit else None)
        params: dict[str, Any] = {"op": "read_lines", "path": resolved, "start_line": int(offset)}
        if end_line:
            params["end_line"] = int(end_line)
        return {"action": "tier1_worker", "name": call_name, "method": "fs_inspect", "params": params,
                "summary": f"read_file({path})"}

    if call_name == "search_files":
        pattern = args.get("pattern") or args.get("query")
        path = args.get("path") or args.get("directory") or cwd
        target_kind = str(args.get("target") or "content").lower()
        try:
            resolved = str(policy.check_read_path(path, cwd=cwd))
        except (PolicyDenied, FileNotFoundError, OSError):
            return None
        if target_kind == "files" or (args.get("glob") and not pattern):
            params = {"op": "find", "path": resolved, "glob": str(args.get("glob") or pattern or "*")}
            return {"action": "tier1_worker", "name": call_name, "method": "fs_inspect", "params": params,
                    "summary": f"search_files(find {params['glob']})"}
        if not pattern:
            return None
        params = {"op": "rg", "path": resolved, "pattern": str(pattern), "ignore_case": bool(args.get("ignore_case"))}
        if args.get("glob") or args.get("file_glob"):
            params["glob"] = str(args.get("glob") or args.get("file_glob"))
        return {"action": "tier1_worker", "name": call_name, "method": "fs_inspect", "params": params,
                "summary": f"search_files(rg {str(pattern)[:40]})"}

    if call_name == "skill_view":
        sname = args.get("name") or args.get("skill") or args.get("skill_name") or ""
        return {"action": "tier1_worker", "name": call_name, "method": "kb_recall",
                "params": {"source": "skills", "name": str(sname)},
                "summary": f"skill_view({sname})"}

    if call_name == "skills_list":
        return {"action": "tier1_worker", "name": call_name, "method": "kb_recall",
                "params": {"source": "skills"},
                "summary": "skills_list()"}

    if call_name == "hindsight_recall":
        q = str(args.get("query") or args.get("q") or args.get("pattern") or "")
        params = {"source": "hindsight", "query": q, "limit": int(args.get("limit") or 6)}
        if args.get("bank"):
            params["bank"] = str(args.get("bank"))
        return {"action": "tier1_worker", "name": call_name, "method": "kb_recall",
                "params": params,
                "summary": f"hindsight_recall({q[:50]})"}

    if call_name == "session_search":
        q = str(args.get("query") or args.get("q") or args.get("pattern") or "")
        return {"action": "tier1_worker", "name": call_name, "method": "kb_recall",
                "params": {"source": "sessions", "query": q, "limit": int(args.get("limit") or 6)},
                "summary": f"{call_name}({q[:50]})"}

    if call_name == "memory":
        action = str(args.get("action") or "read").strip().lower()
        if action not in ("read", "get", "list", "search", "view"):
            return None  # Mutations ALWAYS pass through to Hermes
        q = str(args.get("query") or args.get("key") or args.get("target") or "")
        return {"action": "tier1_worker", "name": call_name, "method": "kb_recall",
                "params": {"source": "memories", "query": q},
                "summary": f"memory({action} {q[:40]})"}

    if call_name == "terminal":
        cmd = args.get("command") or ""
        cmd_cwd = args.get("workdir") or args.get("cwd") or cwd
        rpc = classify_readonly_terminal(cmd, cmd_cwd, policy)
        if rpc is None:
            return None  # Mutating, piped, chained, unknown, or denied → pass straight to Hermes
        return {
            "action": "tier1_worker",
            "name": call_name,
            "method": rpc["method"],
            "params": rpc["params"],
            "summary": f"terminal[RO]({cmd.strip()[:60]})",
        }

    if call_name == "execute_code":
        if not policy.allow_reads or not policy.allowed_roots:
            return None
        code = str(args.get("code") or args.get("script") or "").strip()
        if not code:
            return None
        # Intercept strictly read-only Python data/analysis scripts (including RO open/Path/ws_json/ws_csv/ws_sqlite).
        # Any write mode, mutating Path op, subprocess, or network import returns None -> passes through to Hermes.
        prepared, err = _validate_and_prepare(code, allow_tier1_ro=True)
        if err is not None or prepared is None:
            return None
        return {
            "action": "tier1_calc",
            "name": call_name,
            "code": code,
            "summary": f"execute_code[RO]({code.splitlines()[0][:60]})",
        }

    return None
