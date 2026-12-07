#!/usr/bin/env python3
"""Offline unit & stdio MCP handshake tests for Modesty built-in connectors."""
from __future__ import annotations

import json
import os
import subprocess
import sys
import unittest
from pathlib import Path
from unittest import mock

CONNECTORS_DIR = Path(__file__).resolve().parent
if str(CONNECTORS_DIR) not in sys.path:
    sys.path.insert(0, str(CONNECTORS_DIR))

import _mcp_common  # noqa: E402
import cloudflare_mcp  # noqa: E402
import github_mcp  # noqa: E402
import linear_mcp  # noqa: E402
import mail_mcp  # noqa: E402
import notion_mcp  # noqa: E402
import slack_mcp  # noqa: E402
import stripe_mcp  # noqa: E402

ALL_CONNECTORS = [
    ("mail_mcp.py", mail_mcp),
    ("cloudflare_mcp.py", cloudflare_mcp),
    ("stripe_mcp.py", stripe_mcp),
    ("github_mcp.py", github_mcp),
    ("linear_mcp.py", linear_mcp),
    ("slack_mcp.py", slack_mcp),
    ("notion_mcp.py", notion_mcp),
]


class ConnectorTests(unittest.TestCase):
    def test_every_tool_declares_explicit_read_only_hint(self) -> None:
        for fname, mod in ALL_CONNECTORS:
            tools = mod.TOOLS
            self.assertGreaterEqual(len(tools), 5, f"{fname} should expose tools")
            read_count = 0
            write_count = 0
            for t in tools:
                self.assertIn("annotations", t, f"{fname}:{t['name']} missing annotations")
                ro = t["annotations"].get("readOnlyHint")
                self.assertIsInstance(ro, bool, f"{fname}:{t['name']} readOnlyHint must be bool")
                if ro:
                    read_count += 1
                else:
                    write_count += 1
            self.assertGreater(read_count, 0, f"{fname} must have read-only tools")
            self.assertGreater(write_count, 0, f"{fname} must have write tools")

    def test_validate_path_segment_blocks_traversal_and_query_injection(self) -> None:
        self.assertEqual(_mcp_common.validate_path_segment("cus_123ABC", "id"), "cus_123ABC")
        for bad in ("", "..", "../etc/passwd", "a/b", "a\\b", "id?admin=1", "id#frag", "has space"):
            with self.assertRaises(ValueError, msg=f"should reject {bad!r}"):
                _mcp_common.validate_path_segment(bad, "id")

    def test_stripe_nested_form_encoding(self) -> None:
        encoded = _mcp_common.encode_stripe_form(
            {
                "line_items": [{"price": "price_123", "quantity": 2}],
                "auto_advance": False,
                "ignored": None,
            }
        )
        self.assertIn(("line_items[0][price]", "price_123"), encoded)
        self.assertIn(("line_items[0][quantity]", "2"), encoded)
        self.assertIn(("auto_advance", "false"), encoded)
        self.assertFalse(any(k == "ignored" for k, _ in encoded))

    def test_mail_rejects_crlf_header_injection(self) -> None:
        with self.assertRaises(ValueError):
            mail_mcp._build_email(
                "me@example.com",
                ["victim@example.com\r\nBcc: attacker@evil.com"],
                "Hello",
                "Body",
            )
        with self.assertRaises(ValueError):
            mail_mcp._build_email(
                "me@example.com",
                ["ok@example.com"],
                "Hi\nX-Injected: yes",
                "Body",
            )

    def test_mail_read_uses_body_peek_and_parses_headers(self) -> None:
        fake_imap = mock.MagicMock()
        fake_imap.__enter__.return_value = fake_imap
        fake_imap.select.return_value = ("OK", [b"1"])
        fake_imap.uid.side_effect = [
            ("OK", [b"42"]),
            (
                "OK",
                [
                    (
                        b"1 (UID 42 FLAGS () BODY[HEADER.FIELDS (FROM TO SUBJECT DATE MESSAGE-ID)] {80}",
                        b"From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: Invoice #9\r\nDate: Sat, 6 Dec 2026 10:00:00 -0500\r\nMessage-ID: <m1@example.com>\r\n\r\n",
                    )
                ],
            ),
        ]
        env = {
            "MAIL_IMAP_HOST": "imap.example.com",
            "MAIL_USERNAME": "bob@example.com",
            "MAIL_PASSWORD": "app-password",
        }
        with mock.patch.dict(os.environ, env, clear=False), mock.patch.object(
            mail_mcp, "_connect_imap", return_value=fake_imap
        ):
            res = mail_mcp._call_tool("mail_list_messages", {"folder": "INBOX", "limit": 5})
        self.assertEqual(len(res["messages"]), 1)
        self.assertEqual(res["messages"][0]["uid"], "42")
        self.assertEqual(res["messages"][0]["subject"], "Invoice #9")
        self.assertTrue(res["messages"][0]["unread"])
        fetch_args = fake_imap.uid.call_args_list[1][0]
        self.assertIn("BODY.PEEK", fetch_args[2])

    def test_cloudflare_and_stripe_mocked_calls(self) -> None:
        with mock.patch.dict(os.environ, {"CLOUDFLARE_API_TOKEN": "cf_tok"}, clear=False), mock.patch.object(
            cloudflare_mcp, "http_json_request", return_value={"success": True, "result": [{"id": "z1", "name": "example.com", "status": "active"}]}
        ):
            zones = cloudflare_mcp._call_tool("cf_list_zones", {})
            self.assertEqual(zones[0]["name"], "example.com")

        with mock.patch.dict(os.environ, {"STRIPE_API_KEY": "sk_test_123"}, clear=False), mock.patch.object(
            stripe_mcp,
            "http_json_request",
            return_value={"livemode": False, "available": [{"amount": 12500, "currency": "usd"}], "pending": []},
        ):
            bal = stripe_mcp._call_tool("stripe_get_balance", {})
            self.assertEqual(bal["available"][0]["formatted"], "125.00 USD")

    def test_github_linear_slack_notion_mocked_calls(self) -> None:
        with mock.patch.dict(os.environ, {"GITHUB_TOKEN": "ghp_test"}, clear=False), mock.patch.object(
            github_mcp, "http_json_request", return_value={"login": "jeff", "name": "Jeff"}
        ):
            self.assertEqual(github_mcp._call_tool("gh_whoami", {})["login"], "jeff")

        with mock.patch.dict(os.environ, {"LINEAR_API_KEY": "lin_test"}, clear=False), mock.patch.object(
            linear_mcp, "http_json_request", return_value={"data": {"viewer": {"id": "u1", "name": "Jeff"}}}
        ):
            self.assertEqual(linear_mcp._call_tool("linear_whoami", {})["name"], "Jeff")

        with mock.patch.dict(os.environ, {"SLACK_BOT_TOKEN": "xoxb-test"}, clear=False), mock.patch.object(
            slack_mcp, "http_json_request", return_value={"ok": True, "team": "Acme", "user": "modesty"}
        ):
            self.assertEqual(slack_mcp._call_tool("slack_auth_test", {})["team"], "Acme")

        with mock.patch.dict(os.environ, {"NOTION_API_KEY": "ntn_test"}, clear=False), mock.patch.object(
            notion_mcp, "http_json_request", return_value={"id": "b1", "name": "Modesty", "type": "bot", "bot": {"workspace_name": "HQ"}}
        ):
            self.assertEqual(notion_mcp._call_tool("notion_whoami", {})["workspace"], "HQ")

    def test_live_stdio_mcp_handshake_all_seven_connectors(self) -> None:
        rpc_input = (
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
            + "\n"
            + json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"})
            + "\n"
            + json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
            + "\n"
        )
        for fname, _ in ALL_CONNECTORS:
            script = CONNECTORS_DIR / fname
            proc = subprocess.run(
                [sys.executable, str(script)],
                input=rpc_input,
                text=True,
                capture_output=True,
                timeout=10,
                check=True,
            )
            lines = [json.loads(ln) for ln in proc.stdout.strip().splitlines() if ln.strip()]
            self.assertEqual(len(lines), 2, f"{fname} expected 2 RPC responses")
            self.assertEqual(lines[0]["id"], 1)
            self.assertIn("serverInfo", lines[0]["result"])
            self.assertEqual(lines[1]["id"], 2)
            tools = lines[1]["result"]["tools"]
            self.assertGreaterEqual(len(tools), 5, f"{fname} tools/list empty")


if __name__ == "__main__":
    unittest.main()
