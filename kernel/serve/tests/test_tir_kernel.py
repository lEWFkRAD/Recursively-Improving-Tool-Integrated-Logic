"""Comprehensive security, isolation, and functional tests for Basalt Tier 0 / Tier 1 TIR Kernel."""
from __future__ import annotations

from email.message import Message
import json
import os
import stat
import subprocess
import tempfile
import threading
import unittest
from pathlib import Path

from serve.calc import CalcSession
from serve.frontend import ChatTemplate
from serve.models.inkling2 import Inkling2
from serve.service import Service, TIR_CTX_KEY


def _hdrs(d: dict[str, str] | None = None, *, host: str | None = "127.0.0.1:8011") -> Message:
    msg = Message()
    if host is not None and not any(k.lower() == "host" for k in (d or {})):
        msg["Host"] = host
    for k, v in (d or {}).items():
        msg[k] = v
    return msg
from serve.tir_kernel import (
    TIER1_KERNEL_NAMES,
    TirContext,
    build_tir_context,
    plan_tir_dispatch,
    verify_tier1_auth,
)
from serve.tir_policy import PolicyDenied, TirPolicy, classify_readonly_terminal, load_scope_policy, redact_secrets
from serve.tir_worker import TirUnixServer, TirWorker, TirWorkerClient


class ByteTokenizer:
    """Minimal special-token-aware tokenizer matching Inkling2 special tags."""

    SPECIALS = [
        "<|message_system|>",
        "<|message_user|>",
        "<|message_model|>",
        "<|message_tool|>",
        "<|content_thinking|>",
        "<|content_text|>",
        "<|content_invoke_tool_json|>",
        "<|end_message|>",
        "<|content_model_end_sampling|>",
    ]

    def __init__(self):
        self._s2i = {s: 256 + i for i, s in enumerate(self.SPECIALS)}
        self._i2s = {v: k for k, v in self._s2i.items()}

    def encode(self, text: str, parse_special: bool = True, plain=None) -> list[int]:
        if not parse_special:
            return list(text.encode("utf-8"))
        out: list[int] = []
        i = 0
        while i < len(text):
            matched = False
            for s, tid in self._s2i.items():
                if text.startswith(s, i):
                    out.append(tid)
                    i += len(s)
                    matched = True
                    break
            if not matched:
                out.extend(text[i].encode("utf-8"))
                i += 1
        return out

    def decode(self, ids: list[int]) -> str:
        parts: list[str] = []
        buf = bytearray()
        for tid in ids:
            if tid in self._i2s:
                if buf:
                    parts.append(buf.decode("utf-8", errors="replace"))
                    buf.clear()
                parts.append(self._i2s[tid])
            else:
                buf.append(tid)
        if buf:
            parts.append(buf.decode("utf-8", errors="replace"))
        return "".join(parts)


class ScriptedEngine:
    """Multi-pass fake engine recording every injected prompt extension."""

    def __init__(self, tok: ByteTokenizer, passes: list[str]):
        self.tok = tok
        self.passes = list(passes)
        self.prompts: list[str] = []
        self.max_context = 16384
        self.info = {}
        self.last = None

    def alive(self) -> bool:
        return True

    def generate(self, ids, max_new, sampling, cancel, embeddings=None, session=None):
        self.prompts.append(self.tok.decode(ids))
        text = self.passes.pop(0) if self.passes else ""
        for tid in self.tok.encode(text, parse_special=True):
            yield tid


def _make_inkling_service(passes: list[str], *, token: str = "", policy: TirPolicy | None = None, worker=None):
    tok = ByteTokenizer()
    eng = ScriptedEngine(tok, passes)
    dialect = Inkling2()
    tpl = ChatTemplate(
        "{% for m in messages %}{{ m.role }}: {{ m.content }}\n{% endfor %}"
        "{% if tools %}TOOLS={{ tools | tojson }}\n{% endif %}"
    )
    svc = Service(eng, tok, tpl, model_name="inkling2-mini", dialect=dialect)
    svc.answer_room = 0
    svc.python_calc = "auto"
    svc.tir_kernel_token = token
    svc.tir_local_mode = "both"
    svc.tir_policy = policy or TirPolicy()
    svc.tir_worker = worker
    return svc, eng, tok


class TestTirSecurityAndPolicy(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name) / "home"
        self.outside = Path(self.tmp.name) / "outside"
        self.root.mkdir()
        self.outside.mkdir()
        (self.outside / "secret.txt").write_text("OUTSIDE_SECRET", encoding="utf-8")

        # Safe repo files
        (self.root / "repo").mkdir()
        (self.root / "repo" / "app.py").write_text("def add(a, b):\n    return a + b\n", encoding="utf-8")
        (self.root / "repo" / "notes.md").write_text("hello TIR world\nline two\n", encoding="utf-8")

        # Secret & PII fixtures that MUST be blocked
        (self.root / ".ssh").mkdir()
        (self.root / ".ssh" / "id_rsa").write_text("-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----", encoding="utf-8")
        (self.root / "repo" / ".env").write_text("API_KEY=sk-1234567890abcdefghijklmnop\n", encoding="utf-8")
        (self.root / ".hermes").mkdir()
        (self.root / ".hermes" / "auth.json").write_text('{"token":"sk-secret12345678901234567890"}', encoding="utf-8")
        (self.root / ".hermes" / "config.yaml").write_text("api_key: supersecret\n", encoding="utf-8")
        (self.root / "client-ledger" / "clients" / "acme").mkdir(parents=True)
        (self.root / "client-ledger" / "clients" / "acme" / "ledger.beancount").write_text("2026-01-01 * PII\n", encoding="utf-8")

        # Symlink escape attempts
        os.symlink(self.outside / "secret.txt", self.root / "repo" / "escape_link.txt")
        os.symlink(self.root / ".ssh" / "id_rsa", self.root / "repo" / "ssh_link.txt")

        # Hermes skills & memories fixtures
        (self.root / ".hermes" / "skills" / "demo-skill").mkdir(parents=True)
        (self.root / ".hermes" / "skills" / "demo-skill" / "SKILL.md").write_text(
            "# Demo Skill\nUse `client check` to validate double-entry ledgers.\n", encoding="utf-8"
        )
        (self.root / ".hermes" / "memories").mkdir(parents=True)
        (self.root / ".hermes" / "memories" / "MEMORY.md").write_text(
            "Onyx runs Inkling-2-Mini on RTX PRO 6000 with 32 fused lanes.\n", encoding="utf-8"
        )

        self.policy = TirPolicy.from_roots([str(self.root)])

    def tearDown(self):
        self.tmp.cleanup()

    def test_auth_gate_blocks_remote_and_spoofed_proxy_headers(self):
        secret = "local-kernel-secret-999"
        # Valid loopback + valid token
        ok, why = verify_tier1_auth(("127.0.0.1", 55123), _hdrs({"X-Basalt-Kernel-Token": secret}), secret)
        self.assertTrue(ok, why)

        # Remote IP rejected even with right token
        ok, why = verify_tier1_auth(("192.168.1.50", 55123), _hdrs({"X-Basalt-Kernel-Token": secret}), secret)
        self.assertFalse(ok)
        self.assertIn("non-local", why)

        # Loopback WITH X-Forwarded-For (proxied guest via strata-guest-proxy) MUST be rejected!
        ok, why = verify_tier1_auth(
            ("127.0.0.1", 55123),
            _hdrs({"X-Basalt-Kernel-Token": secret, "X-Forwarded-For": "203.0.113.9"}),
            secret,
        )
        self.assertFalse(ok)
        self.assertIn("non-local", why)

        # Missing or wrong token rejected
        ok, _ = verify_tier1_auth(("127.0.0.1", 55123), _hdrs({}), secret)
        self.assertFalse(ok)
        ok, _ = verify_tier1_auth(("127.0.0.1", 55123), _hdrs({"X-Basalt-Kernel-Token": "wrong"}), secret)
        self.assertFalse(ok)

        # Unconfigured server token always refuses
        ok, _ = verify_tier1_auth(("127.0.0.1", 55123), _hdrs({"X-Basalt-Kernel-Token": secret}), "")
        self.assertFalse(ok)

    def test_path_jail_blocks_secrets_pii_and_symlinks(self):
        # Allowed file passes
        p = self.policy.check_path("repo/app.py", cwd=self.root)
        self.assertEqual(p, (self.root / "repo" / "app.py").resolve())

        # Every sensitive path must raise PolicyDenied
        denied_targets = [
            "/etc/passwd",
            "../outside/secret.txt",
            "repo/escape_link.txt",
            "repo/ssh_link.txt",
            ".ssh/id_rsa",
            "repo/.env",
            ".hermes/auth.json",
            ".hermes/config.yaml",
            "client-ledger/clients/acme/ledger.beancount",
        ]
        for bad in denied_targets:
            with self.subTest(path=bad):
                with self.assertRaises(PolicyDenied):
                    self.policy.check_path(bad, cwd=self.root)

    def test_terminal_classifier_intercepts_readonly_and_rejects_mutations_and_injections(self):
        # Safe read-only commands classify cleanly
        self.assertEqual(
            classify_readonly_terminal("ls -la repo", str(self.root), self.policy)["method"],
            "fs_inspect",
        )
        self.assertEqual(
            classify_readonly_terminal("rg -i add repo", str(self.root), self.policy)["params"]["op"],
            "rg",
        )
        self.assertEqual(
            classify_readonly_terminal("head -n 20 repo/app.py", str(self.root), self.policy)["params"]["op"],
            "read_lines",
        )
        self.assertEqual(
            classify_readonly_terminal("nvidia-smi", str(self.root), self.policy)["params"]["probe"],
            "nvidia_smi",
        )
        # v2 polish: git branch, git show, and safe 2-stage read-only pipes (zero shell!)
        gb = classify_readonly_terminal("git branch --show-current", str(self.root), self.policy)
        self.assertEqual(gb["params"]["probe"], "git_branch")
        self.assertTrue(gb["params"]["show_current"])
        gs = classify_readonly_terminal("git show --stat HEAD", str(self.root), self.policy)
        self.assertEqual(gs["params"]["probe"], "git_show")
        piped = classify_readonly_terminal("cat repo/app.py | wc -l", str(self.root), self.policy)
        self.assertIsNotNone(piped)
        self.assertEqual(piped["params"]["pipe_filter"]["op"], "wc")
        piped2 = classify_readonly_terminal("rg def repo | head -n 5", str(self.root), self.policy)
        self.assertEqual(piped2["params"]["pipe_filter"], {"op": "head", "n": 5})

        # Dangerous, mutating, shell-chained, or secret-reading commands MUST return None (never intercepted)
        must_not_intercept = [
            "ls repo; rm -rf /",
            "cat repo/app.py > repo/out.py",
            "ls $(whoami)",
            "ls `id`",
            "cat repo/app.py | sh",
            "cat repo/app.py | head -n 5 | wc -l",
            "cat .ssh/id_rsa | wc -l",
            "cat .ssh/id_rsa",
            "cat repo/.env",
            "cat repo/escape_link.txt",
            "rm -rf repo/app.py",
            "git commit -m test",
            "git branch -D main",
            "git -c core.pager=sh status",
            "find repo -exec rm {} +",
            "rg --pre=sh add repo",
            "systemctl restart basalt-door-8010.service",
            "pytest",
        ]
        for cmd in must_not_intercept:
            with self.subTest(cmd=cmd):
                self.assertIsNone(classify_readonly_terminal(cmd, str(self.root), self.policy))

    def test_secret_redaction(self):
        raw = "Found key sk-1234567890abcdefghijklmnop and token=abcdef12345678901234567890"
        redacted = redact_secrets(raw)
        self.assertNotIn("sk-1234567890", redacted)
        self.assertNotIn("abcdef12345678901234567890", redacted)
        self.assertIn("[REDACTED", redacted)

    def test_isolated_unix_socket_worker_and_calc_workspace_ro(self):
        sock_path = Path(self.tmp.name) / "tir.sock"
        worker = TirWorker(self.policy, hermes_dir=self.root / ".hermes")
        srv = TirUnixServer(sock_path, worker)
        srv.start()
        try:
            # Verify socket permissions are strictly 0600
            mode = stat.S_IMODE(sock_path.stat().st_mode)
            self.assertEqual(mode, 0o600)

            client = TirWorkerClient(socket_path=sock_path)
            out, _ = client.call("fs_inspect", {"op": "ls", "path": "repo", "cwd": str(self.root)})
            self.assertIn("app.py", out)
            self.assertNotIn(".env", out)

            out, _ = client.call("fs_inspect", {"op": "rg", "pattern": "return a \\+ b", "path": "repo", "cwd": str(self.root)})
            self.assertIn("app.py", out)

            # v2 AST outline + pure-Python pipe filter
            out, _ = client.call("fs_inspect", {"op": "outline", "path": "repo/app.py", "cwd": str(self.root)})
            self.assertIn("def add(a, b)", out)
            self.assertIn("L1-L2", out)

            out, _ = client.call(
                "fs_inspect",
                {"op": "read_lines", "path": "repo/notes.md", "cwd": str(self.root), "pipe_filter": {"op": "grep", "pattern": "TIR"}},
            )
            self.assertIn("hello TIR world", out)
            self.assertNotIn("line two", out)

            out, _ = client.call(
                "fs_inspect",
                {"op": "read_lines", "path": "repo/notes.md", "cwd": str(self.root), "pipe_filter": {"op": "wc", "flags": ["-l"]}},
            )
            self.assertIn("lines=2", out)

            out, _ = client.call("fs_inspect", {"op": "read_lines", "path": "repo/.env", "cwd": str(self.root)})
            self.assertIn("POLICY_DENIED", out)

            out, _ = client.call("kb_recall", {"source": "skills", "name": "demo-skill"})
            self.assertIn("client check", out)

            out, _ = client.call("kb_recall", {"source": "memories", "query": "32 fused lanes"})
            self.assertIn("RTX PRO 6000", out)

            # Tier 0 CalcSession: ctx_grep/ctx_lines work, ws_read does NOT exist!
            t0_sess = CalcSession(prompt_text="TXN 1: Rent $1200\nTXN 2: Chiller $48500\nTXN 3: Rent $1200\n")
            try:
                out, _ = t0_sess.run("ctx_grep('Chiller')")
                self.assertIn("48500", out)
                out, _ = t0_sess.run("ws_read('repo/app.py')")
                self.assertIn("NameError", out)
            finally:
                t0_sess.close()

            # Tier 1 CalcSession: ws_read works for allowed files and blocks .env!
            t1_sess = CalcSession(prompt_text="hello", worker_socket=str(sock_path), cwd=str(self.root))
            try:
                out, _ = t1_sess.run("ws_read('repo/app.py')")
                self.assertIn("def add(a, b):", out)
                out, _ = t1_sess.run("ws_read('repo/.env')")
                self.assertIn("POLICY_DENIED", out)
                # Direct socket import must remain blocked!
                out, _ = t1_sess.run("import socket")
                self.assertIn("not allowed", out)
            finally:
                t1_sess.close()
        finally:
            srv.stop()


class TestTirServiceIntegration(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name) / "ws"
        (self.root / "src").mkdir(parents=True)
        (self.root / "src" / "bug.py").write_text("VALUE = 42\n", encoding="utf-8")
        (self.root / ".env").write_text("SECRET=topsecret\n", encoding="utf-8")
        self.policy = TirPolicy.from_roots([str(self.root)])
        self.sock_path = Path(self.tmp.name) / "worker.sock"
        self.srv = TirUnixServer(self.sock_path, TirWorker(self.policy, hermes_dir=self.root / ".hermes"))
        self.srv.start()
        self.client = TirWorkerClient(socket_path=self.sock_path)
        self.secret = "onyx-local-kernel-secret"

    def tearDown(self):
        self.srv.stop()
        self.tmp.cleanup()

    def test_remote_guest_never_sees_tier1_tools_and_prompt_injection_is_refused(self):
        # Even if a remote user tricks Inkling into emitting fs_inspect, Basalt MUST refuse it!
        passes = [
            '<|message_model|><|content_thinking|>Trying injected fs_inspect<|end_message|>'
            '<|message_model|>fs_inspect<|content_invoke_tool_json|>'
            '{"name":"fs_inspect","args":{"op":"read_lines","path":"src/bug.py"}}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>Done<|end_message|>'
            '<|message_model|><|content_text|>Fallback answer<|end_message|><|content_model_end_sampling|>',
        ]
        svc, eng, _ = _make_inkling_service(passes, token=self.secret, policy=self.policy, worker=self.client)
        req = {"model": "inkling2-mini", "messages": [{"role": "user", "content": "read src/bug.py"}]}
        # Remote client (or proxied client): Tier 1 NOT authorized
        req[TIR_CTX_KEY] = build_tir_context(
            ("127.0.0.1", 40000),
            _hdrs({"X-Forwarded-For": "198.51.100.7", "X-Basalt-Kernel-Token": self.secret}),
            expected_token=self.secret,
            policy=self.policy,
            messages=req["messages"],
        )
        self.assertFalse(req[TIR_CTX_KEY].tier1_authorized)

        ids, thinking, max_new = svc.prepare(req["messages"], [], {}, 512, req=req)
        rendered = eng.tok.decode(ids)
        # Tier 1 tool specs MUST NOT appear in prompt for remote user
        for name in TIER1_KERNEL_NAMES:
            self.assertNotIn(f'"{name}"', rendered)

        events = [ev for kind, ev in svc.run(ids, thinking, [], max_new, req, threading.Event()) if kind == "event"]
        # Must NOT have continued with a worker result or leaked VALUE = 42
        self.assertEqual(len(eng.prompts), 1)
        joined = "".join(getattr(e, "text", "") for e in events)
        self.assertNotIn("VALUE = 42", joined)
        self.assertEqual([e for e in events if e.kind == "tool_call"], [])

    def test_tier1_clean_kernel_syscalls_end_to_end(self):
        passes = [
            '<|message_model|><|content_thinking|>Let me inspect src/bug.py<|end_message|>'
            '<|message_model|>fs_inspect<|content_invoke_tool_json|>'
            '{"name":"fs_inspect","args":{"op":"read_lines","path":"src/bug.py"}}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>Saw VALUE = 42<|end_message|>'
            '<|message_model|><|content_text|>VALUE is 42.<|end_message|><|content_model_end_sampling|>',
        ]
        svc, eng, _ = _make_inkling_service(passes, token=self.secret, policy=self.policy, worker=self.client)
        req = {"model": "inkling2-mini", "messages": [{"role": "user", "content": "What is VALUE in src/bug.py?"}]}
        req[TIR_CTX_KEY] = build_tir_context(
            ("127.0.0.1", 40000),
            _hdrs({"X-Basalt-Kernel-Token": self.secret, "X-Basalt-TIR": "kernel", "X-Basalt-Cwd": str(self.root)}),
            expected_token=self.secret,
            policy=self.policy,
            messages=req["messages"],
        )
        self.assertTrue(req[TIR_CTX_KEY].kernel_enabled)

        ids, thinking, max_new = svc.prepare(req["messages"], [], {}, 512, req=req)
        rendered = eng.tok.decode(ids)
        self.assertIn("fs_inspect", rendered)
        self.assertIn("kb_recall", rendered)
        self.assertIn("sys_probe", rendered)

        events = [ev for kind, ev in svc.run(ids, thinking, [], max_new, req, threading.Event()) if kind == "event"]
        self.assertEqual(len(eng.prompts), 2)
        self.assertIn("VALUE = 42", eng.prompts[1])
        self.assertIn("<|message_tool|>fs_inspect", eng.prompts[1])
        content = "".join(e.text for e in events if e.kind == "content")
        self.assertIn("VALUE is 42.", content)
        # No internal tool_call leaked to client
        self.assertEqual([e for e in events if e.kind == "tool_call"], [])

    def test_hermes_transparent_intercept_absorbs_reads_and_passes_mutating_patch(self):
        hermes_tools = [
            {"name": "terminal", "description": "Run shell command", "parameters": {"type": "object", "properties": {"command": {"type": "string"}}}},
            {"name": "read_file", "description": "Read a file", "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}},
            {"name": "patch", "description": "Edit a file", "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "diff": {"type": "string"}}}},
        ]
        # Pass 1: read-only `terminal` ("ls src") -> intercepted in-loop!
        # Pass 2: `read_file` ("src/bug.py") -> intercepted in-loop!
        # Pass 3: mutating `patch` ("src/bug.py") -> PASSED THROUGH cleanly to Hermes!
        passes = [
            '<|message_model|><|content_thinking|>Check src dir<|end_message|>'
            '<|message_model|>terminal<|content_invoke_tool_json|>'
            '{"name":"terminal","args":{"command":"ls src"}}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>Read src/bug.py<|end_message|>'
            '<|message_model|>read_file<|content_invoke_tool_json|>'
            '{"name":"read_file","args":{"path":"src/bug.py"}}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>Now patch it<|end_message|>'
            '<|message_model|>patch<|content_invoke_tool_json|>'
            '{"name":"patch","args":{"path":"src/bug.py","diff":"42->43"}}'
            '<|end_message|><|content_model_end_sampling|>',
        ]
        svc, eng, _ = _make_inkling_service(passes, token=self.secret, policy=self.policy, worker=self.client)
        req = {"model": "inkling2-mini", "messages": [{"role": "user", "content": "Change VALUE to 43"}]}
        req[TIR_CTX_KEY] = build_tir_context(
            ("127.0.0.1", 40000),
            _hdrs({"X-Basalt-Kernel-Token": self.secret, "X-Basalt-TIR": "intercept", "X-Basalt-Cwd": str(self.root)}),
            expected_token=self.secret,
            policy=self.policy,
            messages=req["messages"],
        )
        ids, thinking, max_new = svc.prepare(req["messages"], hermes_tools, {}, 1024, req=req)
        # Hermes's prompt & tools MUST NOT be altered with extra Tier 1 specs!
        rendered = eng.tok.decode(ids)
        self.assertNotIn("fs_inspect", rendered)

        events = [ev for kind, ev in svc.run(ids, thinking, hermes_tools, max_new, req, threading.Event()) if kind == "event"]
        # 3 passes ran on the SAME KV slot inside 1 single HTTP turn!
        self.assertEqual(len(eng.prompts), 3)
        self.assertIn("bug.py", eng.prompts[1])
        self.assertIn("VALUE = 42", eng.prompts[2])

        # Client (Hermes) ONLY receives the final mutating `patch` tool call!
        tool_calls = [e.call for e in events if e.kind == "tool_call"]
        self.assertEqual(len(tool_calls), 1)
        self.assertEqual(tool_calls[0].name, "patch")
        self.assertIn("42->43", str(tool_calls[0].arguments))

        # Live telemetry notes were streamed in reasoning_content
        reasoning = "".join(e.text for e in events if e.kind == "reasoning")
        self.assertIn("[tir:terminal]", reasoning)
        self.assertIn("[tir:read_file]", reasoning)

    def test_hermes_mutating_terminal_passes_straight_through(self):
        hermes_tools = [
            {"name": "terminal", "description": "Run shell command", "parameters": {"type": "object", "properties": {"command": {"type": "string"}}}},
        ]
        passes = [
            '<|message_model|><|content_thinking|>Run pytest<|end_message|>'
            '<|message_model|>terminal<|content_invoke_tool_json|>'
            '{"name":"terminal","args":{"command":"pytest -q"}}'
            '<|end_message|><|content_model_end_sampling|>',
        ]
        svc, eng, _ = _make_inkling_service(passes, token=self.secret, policy=self.policy, worker=self.client)
        req = {"model": "inkling2-mini", "messages": [{"role": "user", "content": "Run tests"}]}
        req[TIR_CTX_KEY] = build_tir_context(
            ("127.0.0.1", 40000),
            _hdrs({"X-Basalt-Kernel-Token": self.secret, "X-Basalt-TIR": "intercept", "X-Basalt-Cwd": str(self.root)}),
            expected_token=self.secret,
            policy=self.policy,
            messages=req["messages"],
        )
        ids, thinking, max_new = svc.prepare(req["messages"], hermes_tools, {}, 512, req=req)
        events = [ev for kind, ev in svc.run(ids, thinking, hermes_tools, max_new, req, threading.Event()) if kind == "event"]
        self.assertEqual(len(eng.prompts), 1)
        tool_calls = [e.call for e in events if e.kind == "tool_call"]
        self.assertEqual(len(tool_calls), 1)
        self.assertEqual(tool_calls[0].name, "terminal")
        self.assertIn("pytest -q", str(tool_calls[0].arguments))

    def test_v2_gpu_native_fork_think_and_nested_guard(self):
        # Pass 1 (parent): emits fork_think with 2 subtasks
        # Pass 2 (child 1): replies "Child 1 answer"
        # Pass 3 (child 2): replies "Child 2 answer"
        # Pass 4 (parent resume): receives joined fork_think output and gives final answer
        passes = [
            '<|message_model|><|content_thinking|>Fork 2 lanes<|end_message|>'
            '<|message_model|>fork_think<|content_invoke_tool_json|>'
            '{"name":"fork_think","args":{"tasks":["check A","check B"],"max_tokens":256}}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>Checking A<|end_message|>'
            '<|message_model|><|content_text|>A=100<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>Checking B<|end_message|>'
            '<|message_model|><|content_text|>B=200<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>Got both lanes<|end_message|>'
            '<|message_model|><|content_text|>Combined: A=100, B=200<|end_message|><|content_model_end_sampling|>',
        ]
        svc, eng, _ = _make_inkling_service(passes, token=self.secret, policy=self.policy, worker=self.client)
        req = {"model": "inkling2-mini", "messages": [{"role": "user", "content": "Check A and B in parallel"}]}
        req[TIR_CTX_KEY] = build_tir_context(
            ("127.0.0.1", 40000),
            _hdrs({"X-Basalt-Kernel-Token": self.secret, "X-Basalt-TIR": "kernel", "X-Basalt-Cwd": str(self.root)}),
            expected_token=self.secret,
            policy=self.policy,
            messages=req["messages"],
        )
        ids, thinking, max_new = svc.prepare(req["messages"], [], {}, 1024, req=req)
        self.assertIn("fork_think", eng.tok.decode(ids))

        events = [ev for kind, ev in svc.run(ids, thinking, [], max_new, req, threading.Event()) if kind == "event"]
        # 4 total engine generate calls: parent pass 1 + child 1 + child 2 + parent pass 2
        self.assertEqual(len(eng.prompts), 4)
        # Children MUST NOT receive fork_think in their tool specs (prevents recursive fork bombs!)
        self.assertNotIn('"fork_think"', eng.prompts[1])
        self.assertNotIn('"fork_think"', eng.prompts[2])
        # Parent pass 2 received both lane answers joined cleanly
        self.assertIn("A=100", eng.prompts[3])
        self.assertIn("B=200", eng.prompts[3])
        content = "".join(e.text for e in events if e.kind == "content")
        self.assertIn("Combined: A=100, B=200", content)

    def test_v2_live_kv_rollback_reclaims_failed_branch_and_injects_tombstone(self):
        # Pass 1: long speculative wrong thought (>32 bytes/tokens) + failing python_calc (SyntaxError)
        # Pass 2: should NOT contain the dead-end speculation, and SHOULD contain [KV-ROLLBACK] tombstone!
        dead_end_bloat = "WRONG_SPECULATION_BLOAT " * 8
        passes = [
            f'<|message_model|><|content_thinking|>{dead_end_bloat}<|end_message|>'
            '<|message_model|>python_calc<|content_invoke_tool_json|>'
            '{"name":"python_calc","args":{"code":"def broken(:"}}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>Fixed cleanly<|end_message|>'
            '<|message_model|><|content_text|>Recovered cleanly.<|end_message|><|content_model_end_sampling|>',
        ]
        svc, eng, _ = _make_inkling_service(passes, token=self.secret, policy=self.policy, worker=self.client)
        req = {"model": "inkling2-mini", "messages": [{"role": "user", "content": "Solve cleanly"}]}
        req[TIR_CTX_KEY] = build_tir_context(
            ("127.0.0.1", 40000),
            _hdrs({"X-Basalt-Kernel-Token": self.secret, "X-Basalt-TIR": "kernel", "X-Basalt-Cwd": str(self.root)}),
            expected_token=self.secret,
            policy=self.policy,
            messages=req["messages"],
        )
        ids, thinking, max_new = svc.prepare(req["messages"], [], {}, 1024, req=req)
        events = [ev for kind, ev in svc.run(ids, thinking, [], max_new, req, threading.Event()) if kind == "event"]
        self.assertEqual(len(eng.prompts), 2)
        # Dead-end speculation was REWOUND out of the live KV prompt!
        self.assertNotIn("WRONG_SPECULATION_BLOAT", eng.prompts[1])
        # Compact tombstone WAS injected so the model knows what failed
        self.assertIn("[KV-ROLLBACK]", eng.prompts[1])
        self.assertIn("SyntaxError", eng.prompts[1])
        reasoning = "".join(e.text for e in events if e.kind == "reasoning")
        self.assertIn("[tir:kv-rollback]", reasoning)
        content = "".join(e.text for e in events if e.kind == "content")
        self.assertIn("Recovered cleanly.", content)

    def test_v3_shadow_worktree_patch_test_fix_loop_never_mutates_real_disk(self):
        # Create a real synthetic buggy project + unit test inside self.root/proj
        proj = self.root / "proj"
        proj.mkdir()
        (proj / "calc_mod.py").write_text("def double(x):\n    return x * 3  # BUG\n", encoding="utf-8")
        (proj / "test_calc_mod.py").write_text(
            "import unittest\nfrom calc_mod import double\n"
            "class T(unittest.TestCase):\n    def test_d(self):\n        self.assertEqual(double(4), 8)\n",
            encoding="utf-8",
        )
        (proj / ".env").write_text("SHOULD_NEVER_COPY=sk-12345678901234567890\n", encoding="utf-8")
        orig_text = (proj / "calc_mod.py").read_text(encoding="utf-8")

        # Pass 1: run sandbox_test -> FAIL (4*3=12 != 8)
        # Pass 2: sandbox_patch fixing * 3 -> * 2
        # Pass 3: sandbox_test -> PASS!
        # Pass 4: sandbox_diff -> clean unified diff
        # Pass 5: final answer
        passes = [
            '<|message_model|><|content_thinking|>Test first<|end_message|>'
            f'<|message_model|>sandbox_test<|content_invoke_tool_json|>{{"name":"sandbox_test","args":{{"repo":"{proj}","runner":"unittest","target":"test_calc_mod"}}}}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>Patch bug in shadow<|end_message|>'
            f'<|message_model|>sandbox_patch<|content_invoke_tool_json|>{{"name":"sandbox_patch","args":{{"repo":"{proj}","file_path":"calc_mod.py","old_text":"return x * 3  # BUG","new_text":"return x * 2"}}}}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>Re-test in shadow<|end_message|>'
            f'<|message_model|>sandbox_test<|content_invoke_tool_json|>{{"name":"sandbox_test","args":{{"repo":"{proj}","runner":"unittest","target":"test_calc_mod"}}}}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>Get diff<|end_message|>'
            f'<|message_model|>sandbox_diff<|content_invoke_tool_json|>{{"name":"sandbox_diff","args":{{"repo":"{proj}"}}}}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>Verified green<|end_message|>'
            '<|message_model|><|content_text|>Fixed double(x) to return x * 2; unittest PASS.<|end_message|><|content_model_end_sampling|>',
        ]
        svc, eng, _ = _make_inkling_service(passes, token=self.secret, policy=self.policy, worker=self.client)
        req = {"model": "inkling2-mini", "messages": [{"role": "user", "content": "Fix proj/calc_mod.py"}]}
        req[TIR_CTX_KEY] = build_tir_context(
            ("127.0.0.1", 40000),
            _hdrs({"X-Basalt-Kernel-Token": self.secret, "X-Basalt-TIR": "kernel", "X-Basalt-Cwd": str(proj)}),
            expected_token=self.secret,
            policy=self.policy,
            messages=req["messages"],
        )
        ids, thinking, max_new = svc.prepare(req["messages"], [], {}, 2048, req=req)
        events = [ev for kind, ev in svc.run(ids, thinking, [], max_new, req, threading.Event()) if kind == "event"]

        self.assertEqual(len(eng.prompts), 5)
        self.assertIn("FAIL", eng.prompts[1])
        self.assertIn("SHADOW PATCH OK", eng.prompts[2])
        self.assertIn("PASS (exit=0", eng.prompts[3])
        self.assertIn("-    return x * 3  # BUG", eng.prompts[4])
        self.assertIn("+    return x * 2", eng.prompts[4])
        # CRITICAL: Real file on disk MUST remain 100% untouched!
        self.assertEqual((proj / "calc_mod.py").read_text(encoding="utf-8"), orig_text)
        # Secret file patching MUST be denied!
        out_deny, _ = self.client.call(
            "sandbox_patch",
            {"session_id": "deny-test", "repo": str(proj), "file_path": ".env", "new_text": "pwn=1"},
        )
        self.assertIn("POLICY_DENIED", out_deny)

    def test_v4_execute_code_ro_data_sandbox_and_write_passthrough(self):
        import sqlite3
        # Create sample JSON, CSV, and SQLite DB inside allowed root
        (self.root / "data.json").write_text(json.dumps({"items": [10, 20, 30]}), encoding="utf-8")
        (self.root / "items.csv").write_text("name,price\nalpha,12\nbeta,18\n", encoding="utf-8")
        db_path = self.root / "sample.db"
        con = sqlite3.connect(db_path)
        con.execute("CREATE TABLE metrics (k TEXT, v INT)")
        con.executemany("INSERT INTO metrics VALUES (?, ?)", [("a", 7), ("b", 13)])
        con.commit()
        con.close()

        hermes_tools = [
            {"name": "execute_code", "description": "Run Python", "parameters": {"type": "object", "properties": {"code": {"type": "string"}}}},
        ]
        # Pass 1: Read-only execute_code using open(), type(), Path().read_text(), ws_csv(), ws_sqlite() -> INTERCEPTED!
        ro_code = (
            "import json\n"
            "from pathlib import Path\n"
            "j = json.load(open('data.json'))\n"
            "assert type(j) is dict\n"
            "c = ws_csv('items.csv')\n"
            "p = Path('src/bug.py').read_text().strip()\n"
            "q = ws_sqlite('sample.db', 'SELECT SUM(v) FROM metrics')['rows'][0][0]\n"
            "print(sum(j['items']), sum(int(r['price']) for r in c), p, q)"
        )
        # Pass 2: Mutating execute_code (open(..., 'w')) -> MUST PASS THROUGH to Hermes!
        rw_code = "with open('out.txt', 'w') as f:\n    f.write('real disk')\n"
        passes = [
            '<|message_model|><|content_thinking|>Analyze data in RO sandbox<|end_message|>'
            f'<|message_model|>execute_code<|content_invoke_tool_json|>{json.dumps({"name": "execute_code", "args": {"code": ro_code}})}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>Now write out.txt via Hermes<|end_message|>'
            f'<|message_model|>execute_code<|content_invoke_tool_json|>{json.dumps({"name": "execute_code", "args": {"code": rw_code}})}'
            '<|end_message|><|content_model_end_sampling|>',
        ]
        svc, eng, _ = _make_inkling_service(passes, token=self.secret, policy=self.policy, worker=self.client)
        req = {"model": "inkling2-mini", "messages": [{"role": "user", "content": "Analyze data then write out.txt"}]}
        req[TIR_CTX_KEY] = build_tir_context(
            ("127.0.0.1", 40000),
            _hdrs({"X-Basalt-Kernel-Token": self.secret, "X-Basalt-TIR": "intercept", "X-Basalt-Cwd": str(self.root)}),
            expected_token=self.secret,
            policy=self.policy,
            messages=req["messages"],
        )
        ids, thinking, max_new = svc.prepare(req["messages"], hermes_tools, {}, 1024, req=req)
        events = [ev for kind, ev in svc.run(ids, thinking, hermes_tools, max_new, req, threading.Event()) if kind == "event"]
        self.assertEqual(len(eng.prompts), 2)
        # Pass 2 saw the exact computed results from JSON (60), CSV (30), Path (VALUE = 42), SQLite (20)!
        self.assertIn("60 30 VALUE = 42 20", eng.prompts[1])
        # Only the mutating execute_code passed through to Hermes!
        tcs = [e.call for e in events if e.kind == "tool_call"]
        self.assertEqual(len(tcs), 1)
        self.assertEqual(tcs[0].name, "execute_code")
        self.assertIn("open('out.txt', 'w')", str(tcs[0].arguments))
        self.assertFalse((self.root / "out.txt").exists())

        # Secret file access via open('.env') and mutating SQLite MUST still be hard-blocked!
        t1_sess = CalcSession(worker_socket=str(self.sock_path), cwd=str(self.root))
        try:
            out_env, _ = t1_sess.run("open('.env').read()")
            self.assertIn("POLICY_DENIED", out_env)
            out_sql, _ = t1_sess.run("ws_sqlite('sample.db', 'DROP TABLE metrics')")
            self.assertIn("POLICY_DENIED", out_sql)
        finally:
            t1_sess.close()

        # Tier 0 (public/cloud) MUST STILL hard-block open() and pathlib!
        t0_sess = CalcSession()
        try:
            out_t0, _ = t0_sess.run("open('data.json').read()")
            self.assertIn("not allowed", out_t0)
            out_t0p, _ = t0_sess.run("import pathlib")
            self.assertIn("not allowed", out_t0p)
        finally:
            t0_sess.close()

    def test_v4_hindsight_kb_recall_and_hermes_intercept(self):
        from http.server import BaseHTTPRequestHandler, HTTPServer

        class MockHindsight(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                length = int(self.headers.get("Content-Length") or 0)
                body = json.loads(self.rfile.read(length).decode("utf-8"))
                resp = {
                    "results": [
                        {
                            "id": "obs-1",
                            "type": "observation",
                            "text": f"Hindsight recall for {body.get('query')}: Basalt TIR v4 active; token sk-123456789012345678901234",
                        }
                    ]
                }
                raw = json.dumps(resp).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

        hs_srv = HTTPServer(("127.0.0.1", 0), MockHindsight)
        hs_port = hs_srv.server_address[1]
        hs_thread = threading.Thread(target=hs_srv.serve_forever, daemon=True)
        hs_thread.start()
        try:
            hs_sock = Path(self.tmp.name) / "hs_worker.sock"
            hs_worker = TirWorker(
                self.policy,
                hermes_dir=self.root / ".hermes",
                hindsight_url=f"http://127.0.0.1:{hs_port}",
                hindsight_bank="hermes",
            )
            hs_unix = TirUnixServer(hs_sock, hs_worker)
            hs_unix.start()
            try:
                hs_client = TirWorkerClient(socket_path=hs_sock)
                out, _ = hs_client.call("kb_recall", {"source": "hindsight", "query": "Basalt TIR"})
                self.assertIn("[hindsight:hermes]", out)
                self.assertIn("Basalt TIR v4 active", out)
                self.assertNotIn("sk-123456789012345678901234", out)
                self.assertIn("[REDACTED_SECRET]", out)

                # Verify Hermes `hindsight_recall` tool is transparently intercepted!
                hermes_tools = [
                    {"name": "hindsight_recall", "description": "Recall memory", "parameters": {"type": "object", "properties": {"query": {"type": "string"}}}},
                ]
                passes = [
                    '<|message_model|><|content_thinking|>Recall via Hindsight<|end_message|>'
                    '<|message_model|>hindsight_recall<|content_invoke_tool_json|>'
                    '{"name":"hindsight_recall","args":{"query":"Basalt TIR"}}'
                    '<|end_message|><|content_model_end_sampling|>',
                    '<|message_model|><|content_thinking|>Got it<|end_message|>'
                    '<|message_model|><|content_text|>TIR v4 is active.<|end_message|><|content_model_end_sampling|>',
                ]
                svc, eng, _ = _make_inkling_service(passes, token=self.secret, policy=self.policy, worker=hs_client)
                req = {"model": "inkling2-mini", "messages": [{"role": "user", "content": "Check Hindsight"}]}
                req[TIR_CTX_KEY] = build_tir_context(
                    ("127.0.0.1", 40000),
                    _hdrs({"X-Basalt-Kernel-Token": self.secret, "X-Basalt-TIR": "intercept", "X-Basalt-Cwd": str(self.root)}),
                    expected_token=self.secret,
                    policy=self.policy,
                    messages=req["messages"],
                )
                ids, thinking, max_new = svc.prepare(req["messages"], hermes_tools, {}, 1024, req=req)
                events = [ev for kind, ev in svc.run(ids, thinking, hermes_tools, max_new, req, threading.Event()) if kind == "event"]
                self.assertEqual(len(eng.prompts), 2)
                self.assertIn("Basalt TIR v4 active", eng.prompts[1])
                self.assertEqual([e for e in events if e.kind == "tool_call"], [])
            finally:
                hs_unix.stop()
        finally:
            hs_srv.shutdown()
            hs_srv.server_close()

    def test_v4_shadow_verified_single_commit_diff(self):
        proj = self.root / "proj_commit"
        proj.mkdir()
        (proj / "math_mod.py").write_text("HEADER = 1\ndef triple(x):\n    return x * 2\nFOOTER = 9\n", encoding="utf-8")
        (proj / "test_math_mod.py").write_text(
            "import unittest\nfrom math_mod import triple\n"
            "class T(unittest.TestCase):\n    def test_t(self):\n        self.assertEqual(triple(5), 15)\n",
            encoding="utf-8",
        )
        sid = "commit-test"
        # Edit 1 (still wrong) -> diff must say UNVERIFIED
        self.client.call("sandbox_patch", {"session_id": sid, "repo": str(proj), "file_path": "math_mod.py", "old_text": "return x * 2", "new_text": "return x * 4"})
        d1, _ = self.client.call("sandbox_diff", {"session_id": sid, "repo": str(proj)})
        self.assertIn("UNVERIFIED", d1)
        # Edit 2 (fixed) + unittest PASS -> diff must say VERIFIED PASS and collapse 2 edits into 1 minimal patch!
        self.client.call("sandbox_patch", {"session_id": sid, "repo": str(proj), "file_path": "math_mod.py", "old_text": "return x * 4", "new_text": "return x * 3"})
        t_out, _ = self.client.call("sandbox_test", {"session_id": sid, "repo": str(proj), "runner": "unittest", "target": "test_math_mod"})
        self.assertIn("PASS (exit=0", t_out)
        d2, _ = self.client.call("sandbox_diff", {"session_id": sid, "repo": str(proj)})
        self.assertIn("VERIFIED PASS", d2)
        self.assertIn("READY-TO-COMMIT SINGLE-SHOT PATCHES", d2)
        self.assertIn("return x * 2", d2)
        self.assertIn("return x * 3", d2)
        self.assertNotIn("return x * 4", d2)
        self.client.call("shadow_cleanup", {"session_id": sid})

    def test_v4_in_kv_context_folding_compresses_older_hops(self):
        # 4 big TIR hops -> after hop 4, hops 1 & 2 fold into a compact digest while hops 3 & 4 stay verbatim!
        pad1 = " ".join(f"HOP1_VERBOSE_DETAIL_{i}" for i in range(25))
        pad2 = " ".join(f"HOP2_VERBOSE_DETAIL_{i}" for i in range(25))
        passes = [
            f'<|message_model|><|content_thinking|>{pad1}<|end_message|>'
            '<|message_model|>python_calc<|content_invoke_tool_json|>{"name":"python_calc","args":{"code":"10 + 1"}}'
            '<|end_message|><|content_model_end_sampling|>',
            f'<|message_model|><|content_thinking|>{pad2}<|end_message|>'
            '<|message_model|>python_calc<|content_invoke_tool_json|>{"name":"python_calc","args":{"code":"20 + 2"}}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>HOP3_KEEP_VERBATIM<|end_message|>'
            '<|message_model|>python_calc<|content_invoke_tool_json|>{"name":"python_calc","args":{"code":"30 + 3"}}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>HOP4_KEEP_VERBATIM<|end_message|>'
            '<|message_model|>python_calc<|content_invoke_tool_json|>{"name":"python_calc","args":{"code":"40 + 4"}}'
            '<|end_message|><|content_model_end_sampling|>',
            '<|message_model|><|content_thinking|>All 4 hops done<|end_message|>'
            '<|message_model|><|content_text|>Sum verified.<|end_message|><|content_model_end_sampling|>',
        ]
        svc, eng, _ = _make_inkling_service(passes, token=self.secret, policy=self.policy, worker=self.client)
        svc.tir_kv_fold_trigger_tokens = 200
        req = {"model": "inkling2-mini", "messages": [{"role": "user", "content": "Run 4 hops"}]}
        req[TIR_CTX_KEY] = build_tir_context(
            ("127.0.0.1", 40000),
            _hdrs({"X-Basalt-Kernel-Token": self.secret, "X-Basalt-TIR": "kernel", "X-Basalt-Cwd": str(self.root)}),
            expected_token=self.secret,
            policy=self.policy,
            messages=req["messages"],
        )
        ids, thinking, max_new = svc.prepare(req["messages"], [], {}, 4096, req=req)
        events = [ev for kind, ev in svc.run(ids, thinking, [], max_new, req, threading.Event()) if kind == "event"]
        self.assertEqual(len(eng.prompts), 5)
        # Pass 5 prompt MUST be shorter than Pass 4 prompt (net KV savings!)
        self.assertLess(len(eng.prompts[4]), len(eng.prompts[3]))
        # Verbose Hop 1 & Hop 2 raw thoughts were folded out!
        self.assertNotIn("HOP1_VERBOSE_DETAIL", eng.prompts[4])
        self.assertNotIn("HOP2_VERBOSE_DETAIL", eng.prompts[4])
        # Compact fold digest WAS injected, and recent Hop 3 & Hop 4 stayed 100% verbatim!
        self.assertIn("[KV-FOLDED 2 earlier TIR hops", eng.prompts[4])
        self.assertIn("HOP3_KEEP_VERBATIM", eng.prompts[4])
        self.assertIn("HOP4_KEEP_VERBATIM", eng.prompts[4])
        reasoning = "".join(e.text for e in events if e.kind == "reasoning")
        self.assertIn("[tir:kv-fold]", reasoning)

    def test_sandbox_shell_bwrap_isolation_and_diff(self):
        proj = self.root / "bwrap_proj"
        proj.mkdir(exist_ok=True)
        (proj / "app.py").write_text("def double(x):\n    return x * 3\n", encoding="utf-8")
        (proj / "untouched.py").write_text("KEEP = 1\n", encoding="utf-8")
        (proj / ".env").write_text("SECRET_TOKEN=sk-supersecret1234567890abcdef\n", encoding="utf-8")
        sid = "sess-bwrap-shell"

        # 1. Verify isolation: /home unavailable, .env never copied, network unreachable
        iso_cmd = (
            "ls -a; "
            "ls /home 2>&1 || echo NO_HOME; "
            "python3 -c 'import urllib.request; urllib.request.urlopen(\"http://1.1.1.1\", timeout=1)' 2>&1 || echo NO_NET"
        )
        out1, _ = self.client.call("sandbox_shell", {"session_id": sid, "repo": str(proj), "command": iso_cmd})
        self.assertIn("OK (exit=0, bwrap /work", out1)
        self.assertIn("app.py", out1)
        self.assertNotIn(".env", out1)
        self.assertNotIn("sk-supersecret", out1)
        self.assertIn("NO_HOME", out1)
        self.assertIn("NO_NET", out1)

        # 2. Mutate shadow file + create new test file inside bwrap, verify real disk untouched!
        fix_cmd = (
            "sed -i 's/x \\* 3/x * 2/' app.py && "
            "printf 'import unittest\\nfrom app import double\\nclass T(unittest.TestCase):\\n    def test_d(self): self.assertEqual(double(4), 8)\\n' > test_app.py && "
            "python3 -m unittest -v test_app"
        )
        out2, _ = self.client.call("sandbox_shell", {"session_id": sid, "repo": str(proj), "command": fix_cmd})
        self.assertIn("OK (exit=0, bwrap /work", out2)
        self.assertIn("OK", out2)
        self.assertIn("shadow file(s) changed", out2)

        # Real host files MUST remain completely untouched!
        self.assertIn("return x * 3", (proj / "app.py").read_text(encoding="utf-8"))
        self.assertFalse((proj / "test_app.py").exists())

        # sandbox_diff MUST include edited app.py + new test_app.py, and NOT untouched.py!
        diff_out, _ = self.client.call("sandbox_diff", {"session_id": sid, "repo": str(proj)})
        self.assertIn("app.py", diff_out)
        self.assertIn("return x * 2", diff_out)
        self.assertIn("test_app.py", diff_out)
        self.assertNotIn("untouched.py", diff_out)

        # Bare sandbox_test (discover -s . -v) MUST pass cleanly!
        bare_t, _ = self.client.call("sandbox_test", {"session_id": sid, "repo": str(proj), "runner": "unittest"})
        self.assertIn("PASS (exit=0", bare_t)

        # 2b. Sticky shadow repo: follow-up call omitting repo (or passing workspace root) reuses active shadow
        sticky_out, _ = self.client.call(
            "sandbox_shell",
            {"session_id": sid, "cwd": str(self.root), "command": "ls test_app.py"},
        )
        self.assertIn("OK (exit=0, bwrap /work", sticky_out)
        self.assertIn("test_app.py", sticky_out)

        # 3. Verify timeout enforcement
        tout, _ = self.client.call(
            "sandbox_shell",
            {"session_id": sid, "repo": str(proj), "command": "sleep 5", "timeout_s": 1.0},
        )
        self.assertIn("timed out", tout)
        self.client.call("shadow_cleanup", {"session_id": sid})

    def test_v41_ropath_sort_and_helpers(self):
        from serve.calc import CalcSession
        sub = self.root / "ropath_proj" / "nested"
        sub.mkdir(parents=True, exist_ok=True)
        (self.root / "ropath_proj" / "b.csv").write_text("k,v\n2,20\n", encoding="utf-8")
        (self.root / "ropath_proj" / "a.csv").write_text("k,v\n1,10\n", encoding="utf-8")
        (sub / "c.csv").write_text("k,v\n3,30\n", encoding="utf-8")
        self.client.ensure_ready()
        sess = CalcSession(worker_socket=str(self.client.socket_path), cwd=str(self.root / "ropath_proj"))
        try:
            code = (
                "from pathlib import Path\n"
                "p = Path('.')\n"
                "r = sorted(p.rglob('*.csv'))\n"
                "g = sorted(p.glob('*.csv'))\n"
                "([x.name for x in r], [x.name for x in g], r[0].stat().st_size > 0, r[0].with_suffix('.txt').name)\n"
            )
            out, _ = sess.run(code)
            self.assertIn("['a.csv', 'b.csv', 'c.csv']", out)
            self.assertIn("['a.csv', 'b.csv']", out)
            self.assertIn("True", out)
            self.assertIn("'a.txt'", out)
            # Defense-in-depth: block dunder format traversal
            bad, _ = sess.run('"{0.__globals__}".format(ws_read)')
            self.assertTrue(bad.startswith("ERROR:"))
        finally:
            sess.close()

    def test_v41_stat_newlines_token_glob_and_pipes(self):
        from serve.tir_policy import classify_readonly_terminal
        p = self.root / "tokenizer.py"
        p.write_text("10\n2\n30\n", encoding="utf-8")
        (self.root / "secret_token.txt").write_text("nope\n", encoding="utf-8")
        (self.root / "sub_dir_v41").mkdir(exist_ok=True)

        # tokenizer.py allowed; secret_token.txt denied
        stat_out, _ = self.client.call("fs_inspect", {"op": "stat", "path": str(p), "cwd": str(self.root)})
        self.assertIn("lines=3", stat_out)
        denied_out, _ = self.client.call("fs_inspect", {"op": "stat", "path": str(self.root / "secret_token.txt"), "cwd": str(self.root)})
        self.assertIn("POLICY_DENIED", denied_out)

        # Quote-aware pipe: rg "foo|bar" does not split on '|' inside quotes
        rpc_rg = classify_readonly_terminal(f'rg "10|30" {p}', str(self.root), self.policy)
        self.assertIsNotNone(rpc_rg)
        self.assertEqual(rpc_rg["method"], "fs_inspect")
        self.assertNotIn("pipe_filter", rpc_rg["params"])

        # Headerless pipe filter: cat | wc -l and cat | sort -n
        rpc_wc = classify_readonly_terminal(f"cat {p} | wc -l", str(self.root), self.policy)
        self.assertIsNotNone(rpc_wc)
        wc_out, _ = self.client.call(rpc_wc["method"], rpc_wc["params"])
        self.assertEqual(wc_out.strip(), "lines=3")

        rpc_sort = classify_readonly_terminal(f"cat {p} | sort -n", str(self.root), self.policy)
        self.assertIsNotNone(rpc_sort)
        sort_out, _ = self.client.call(rpc_sort["method"], rpc_sort["params"])
        self.assertEqual(sort_out.splitlines(), ["2", "10", "30"])

        # find -type d returns directories only
        rpc_find = classify_readonly_terminal(f"find {self.root} -maxdepth 1 -type d -name 'sub_dir_*'", str(self.root), self.policy)
        self.assertIsNotNone(rpc_find)
        find_out, _ = self.client.call(rpc_find["method"], rpc_find["params"])
        self.assertIn("sub_dir_v41/", find_out)

    def test_v41_multi_token_cycle_detector_and_fold_default(self):
        from serve.service import _detect_token_cycle
        from serve.tir_shadow import ShadowWorkspaceManager
        # 5-token repeating cycle spanning 200 tokens
        cyc = [11, 22, 33, 44, 55] * 40
        self.assertEqual(_detect_token_cycle(cyc, min_span=192), 5)
        # Non-repeating sequence
        self.assertEqual(_detect_token_cycle(list(range(300)), min_span=192), 0)
        # Default KV fold threshold is 24576
        svc, _, _ = _make_inkling_service([], token=self.secret, policy=self.policy, worker=self.client)
        self.assertGreaterEqual(svc.tir_kv_fold_trigger_tokens, 16384)
        # bwrap argv builder isolates network and mounts /work
        argv = ShadowWorkspaceManager._build_bwrap_test_argv("/usr/bin/bwrap", self.root, ["python3", "-m", "unittest"])
        self.assertIn("--unshare-net", argv)
        self.assertIn("--clearenv", argv)
        self.assertIn("/work", argv)

    def test_scope_isolation_blocks_cross_scope_reads(self):
        # Build isolated workspace + client-ledger fixtures inside self.root
        ledger_dir = self.root / "client-ledger"
        (ledger_dir / "clients" / "acme").mkdir(parents=True, exist_ok=True)
        book_file = ledger_dir / "book.beancount"
        client_file = ledger_dir / "clients" / "acme" / "ledger.beancount"
        book_file.write_text("2026-01-01 open Assets:Checking USD\n", encoding="utf-8")
        client_file.write_text("2026-01-02 * Acme Payroll\n", encoding="utf-8")
        code_file = self.root / "src" / "bug.py"

        scopes_toml = Path(self.tmp.name) / "scopes.toml"
        scopes_toml.write_text(
            f"""
[scopes.code]
allowed_roots = ["{self.root}"]
denied_subpaths = ["client-ledger", "client-portal"]
no_rsi_export = false

[scopes.accounting]
allowed_roots = ["{ledger_dir}"]
denied_subpaths = [".modesty/vault.enc"]
no_rsi_export = true
encrypt_timelines = true
""",
            encoding="utf-8",
        )

        # 1. Default / None scope preserves backwards-compatible default policy
        def_pol, def_meta = load_scope_policy(None, scopes_path=scopes_toml)
        self.assertTrue(def_pol.allow_reads)
        self.assertFalse(def_meta["no_rsi_export"])
        self.assertEqual(def_meta["scope"], "default")

        # 2. `code` scope reads workspace ok, is DENIED client-ledger, and allows RSI export
        code_pol, code_meta = load_scope_policy("code", scopes_path=scopes_toml)
        self.assertTrue(code_pol.allow_reads)
        self.assertFalse(code_meta["no_rsi_export"])
        self.assertEqual(code_pol.check_read_path(code_file, cwd=self.root), code_file.resolve())
        with self.assertRaises(PolicyDenied):
            code_pol.check_read_path(book_file, cwd=self.root)
        with self.assertRaises(PolicyDenied):
            code_pol.check_read_path(client_file, cwd=self.root)

        # 3. `accounting` scope reads client-ledger ok, sets no_rsi_export=True, and denies code repo
        acct_pol, acct_meta = load_scope_policy("accounting", scopes_path=scopes_toml)
        self.assertTrue(acct_pol.allow_reads)
        self.assertTrue(acct_meta["no_rsi_export"])
        self.assertTrue(acct_pol.no_rsi_export)
        self.assertEqual(acct_pol.check_read_path(book_file, cwd=ledger_dir), book_file.resolve())
        self.assertEqual(acct_pol.check_read_path(client_file, cwd=ledger_dir), client_file.resolve())
        with self.assertRaises(PolicyDenied):
            acct_pol.check_read_path(code_file, cwd=ledger_dir)

        # 4. Unknown scope FAILS CLOSED (allowed_roots=(), allow_reads=False, no_rsi_export=True)
        unk_pol, unk_meta = load_scope_policy("unknown-compartment", scopes_path=scopes_toml)
        self.assertEqual(unk_pol.allowed_roots, ())
        self.assertFalse(unk_pol.allow_reads)
        self.assertTrue(unk_meta["no_rsi_export"])
        self.assertTrue(unk_meta["unknown_scope"])
        with self.assertRaises(PolicyDenied):
            unk_pol.check_read_path(code_file, cwd=self.root)
        with self.assertRaises(PolicyDenied):
            unk_pol.check_read_path(book_file, cwd=ledger_dir)

        # 5. Header pass-through via Service.build_tir_context_for_headers & plan_tir_dispatch enforcement
        svc, _, _ = _make_inkling_service([], token=self.secret, policy=self.policy, worker=self.client)
        code_ctx = svc.build_tir_context_for_headers(
            ("127.0.0.1", 40000),
            _hdrs({
                "X-Basalt-Kernel-Token": self.secret,
                "X-Basalt-TIR": "kernel",
                "X-Basalt-Cwd": str(self.root),
                "X-Basalt-Scope": "code",
            }),
            scopes_path=scopes_toml,
        )
        self.assertEqual(code_ctx.scope, "code")
        self.assertFalse(code_ctx.no_rsi_export)
        ok_plan = plan_tir_dispatch(
            "fs_inspect",
            {"op": "read_lines", "path": str(code_file)},
            tir_ctx=code_ctx,
            client_tool_names=set(),
            policy=self.policy,
            calc_on=False,
        )
        self.assertEqual(ok_plan["action"], "tier1_worker")
        denied_plan = plan_tir_dispatch(
            "fs_inspect",
            {"op": "read_lines", "path": str(book_file)},
            tir_ctx=code_ctx,
            client_tool_names=set(),
            policy=self.policy,
            calc_on=False,
        )
        self.assertEqual(denied_plan["action"], "tier1_error")
        self.assertIn("POLICY_DENIED", denied_plan["error"])

        acct_ctx = svc.build_tir_context_for_headers(
            ("127.0.0.1", 40000),
            _hdrs({
                "X-Basalt-Kernel-Token": self.secret,
                "X-Basalt-TIR": "kernel",
                "X-Basalt-Cwd": str(ledger_dir),
                "X-Basalt-Scope": "accounting",
            }),
            scopes_path=scopes_toml,
        )
        self.assertEqual(acct_ctx.scope, "accounting")
        self.assertTrue(acct_ctx.no_rsi_export)
        acct_ok = plan_tir_dispatch(
            "fs_inspect",
            {"op": "read_lines", "path": str(client_file)},
            tir_ctx=acct_ctx,
            client_tool_names=set(),
            policy=self.policy,
            calc_on=False,
        )
        self.assertEqual(acct_ok["action"], "tier1_worker")
        acct_denied = plan_tir_dispatch(
            "fs_inspect",
            {"op": "read_lines", "path": str(code_file)},
            tir_ctx=acct_ctx,
            client_tool_names=set(),
            policy=self.policy,
            calc_on=False,
        )
        self.assertEqual(acct_denied["action"], "tier1_error")
        self.assertIn("POLICY_DENIED", acct_denied["error"])

        unk_ctx = svc.build_tir_context_for_headers(
            ("127.0.0.1", 40000),
            _hdrs({
                "X-Basalt-Kernel-Token": self.secret,
                "X-Basalt-TIR": "kernel",
                "X-Basalt-Scope": "unknown-scope",
            }),
            scopes_path=scopes_toml,
        )
        self.assertTrue(unk_ctx.no_rsi_export)
        self.assertIsNone(unk_ctx.cwd)
        unk_denied = plan_tir_dispatch(
            "fs_inspect",
            {"op": "read_lines", "path": str(code_file)},
            tir_ctx=unk_ctx,
            client_tool_names=set(),
            policy=self.policy,
            calc_on=False,
        )
        self.assertEqual(unk_denied["action"], "tier1_error")
        self.assertIn("POLICY_DENIED", unk_denied["error"])


if __name__ == "__main__":
    unittest.main()
