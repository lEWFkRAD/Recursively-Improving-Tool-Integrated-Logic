#!/usr/bin/env python3
"""Zero-dependency Slack Web API MCP connector for Modesty."""
from __future__ import annotations

import os
from typing import Any

from _mcp_common import clamp_int, http_json_request, run_mcp_server, tool_spec

SLACK_API_BASE = "https://slack.com/api"


def _token() -> str:
    tok = os.environ.get("SLACK_BOT_TOKEN", "").strip()
    if not tok:
        raise RuntimeError(
            "SLACK_BOT_TOKEN is not set (configure the Slack connector in Modesty)"
        )
    return tok


def _slack_api(
    endpoint: str,
    *,
    method: str = "GET",
    params: dict[str, Any] | None = None,
    body: dict[str, Any] | None = None,
) -> dict[str, Any]:
    resp = http_json_request(
        method,
        f"{SLACK_API_BASE}/{endpoint.lstrip('/')}",
        headers={"Authorization": f"Bearer {_token()}"},
        params=params,
        json_body=body,
    )
    if not isinstance(resp, dict) or not resp.get("ok"):
        err = resp.get("error") if isinstance(resp, dict) else str(resp)
        raise RuntimeError(f"Slack API error ({endpoint}): {err}")
    return resp


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "slack_auth_test",
        "Verify the Slack bot token and return workspace/bot identity.",
        read_only=True,
    ),
    tool_spec(
        "slack_list_channels",
        "List Slack channels accessible to the bot.",
        properties={
            "types": {
                "type": "string",
                "description": "Comma-separated channel types (default public_channel,private_channel).",
                "default": "public_channel,private_channel",
            },
            "limit": {"type": "integer", "description": "Max channels (1-100, default 40).", "default": 40},
        },
        read_only=True,
    ),
    tool_spec(
        "slack_read_channel",
        "Read recent messages from a Slack channel.",
        properties={
            "channel": {"type": "string", "description": "Slack channel ID (e.g. C01234567)."},
            "limit": {"type": "integer", "description": "Max messages (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "slack_read_thread",
        "Read replies in a Slack message thread.",
        properties={
            "channel": {"type": "string", "description": "Slack channel ID."},
            "thread_ts": {"type": "string", "description": "Parent message timestamp (ts)."},
            "limit": {"type": "integer", "description": "Max replies (1-50, default 30).", "default": 30},
        },
        required=["channel", "thread_ts"],
        read_only=True,
    ),
    tool_spec(
        "slack_search_messages",
        "Search Slack messages (requires search:read scope).",
        properties={
            "query": {"type": "string", "description": "Slack search query."},
            "count": {"type": "integer", "description": "Max matches (1-30, default 15).", "default": 15},
        },
        required=["query"],
        read_only=True,
    ),
    tool_spec(
        "slack_list_users",
        "List workspace users (ID, display name, real name).",
        properties={
            "limit": {"type": "integer", "description": "Max users (1-100, default 50).", "default": 50},
        },
        read_only=True,
    ),
    tool_spec(
        "slack_post_message",
        "Post a message to a Slack channel.",
        properties={
            "channel": {"type": "string", "description": "Slack channel ID (defaults to SLACK_DEFAULT_CHANNEL)."},
            "text": {"type": "string", "description": "Message text (Slack mrkdwn)."},
        },
        required=["text"],
        read_only=False,
    ),
    tool_spec(
        "slack_reply_thread",
        "Reply inside a Slack thread.",
        properties={
            "channel": {"type": "string", "description": "Slack channel ID."},
            "thread_ts": {"type": "string", "description": "Parent message timestamp (ts)."},
            "text": {"type": "string", "description": "Reply text."},
        },
        required=["channel", "thread_ts", "text"],
        read_only=False,
    ),
    tool_spec(
        "slack_add_reaction",
        "Add an emoji reaction to a Slack message.",
        properties={
            "channel": {"type": "string", "description": "Slack channel ID."},
            "timestamp": {"type": "string", "description": "Message timestamp (ts)."},
            "name": {"type": "string", "description": "Emoji name without colons (e.g. thumbsup)."},
        },
        required=["channel", "timestamp", "name"],
        read_only=False,
    ),
]


def _resolve_channel(args: dict[str, Any]) -> str:
    ch = str(args.get("channel") or os.environ.get("SLACK_DEFAULT_CHANNEL") or "").strip()
    if not ch:
        raise ValueError("channel ID is required (or set SLACK_DEFAULT_CHANNEL)")
    return ch


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "slack_auth_test":
        r = _slack_api("auth.test", method="POST", body={})
        return {"team": r.get("team"), "user": r.get("user"), "team_id": r.get("team_id"), "user_id": r.get("user_id")}

    if name == "slack_list_channels":
        limit = clamp_int(args.get("limit"), 40, 1, 100)
        r = _slack_api(
            "conversations.list",
            params={"types": args.get("types") or "public_channel,private_channel", "limit": limit, "exclude_archived": True},
        )
        return [
            {
                "id": c.get("id"),
                "name": c.get("name"),
                "is_private": c.get("is_private"),
                "is_member": c.get("is_member"),
                "num_members": c.get("num_members"),
                "topic": (c.get("topic") or {}).get("value"),
            }
            for c in (r.get("channels") or [])
        ]

    if name == "slack_read_channel":
        ch = _resolve_channel(args)
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        r = _slack_api("conversations.history", params={"channel": ch, "limit": limit})
        return [
            {
                "ts": m.get("ts"),
                "user": m.get("user"),
                "text": m.get("text"),
                "thread_ts": m.get("thread_ts"),
                "reply_count": m.get("reply_count", 0),
            }
            for m in (r.get("messages") or [])
        ]

    if name == "slack_read_thread":
        ch = _resolve_channel(args)
        ts = str(args.get("thread_ts") or "").strip()
        limit = clamp_int(args.get("limit"), 30, 1, 50)
        r = _slack_api("conversations.replies", params={"channel": ch, "ts": ts, "limit": limit})
        return [
            {"ts": m.get("ts"), "user": m.get("user"), "text": m.get("text")}
            for m in (r.get("messages") or [])
        ]

    if name == "slack_search_messages":
        q = str(args.get("query") or "").strip()
        if not q:
            raise ValueError("query is required")
        count = clamp_int(args.get("count"), 15, 1, 30)
        r = _slack_api("search.messages", params={"query": q, "count": count})
        matches = (r.get("messages") or {}).get("matches") or []
        return [
            {
                "channel": (m.get("channel") or {}).get("name"),
                "user": m.get("username"),
                "ts": m.get("ts"),
                "text": m.get("text"),
                "permalink": m.get("permalink"),
            }
            for m in matches
        ]

    if name == "slack_list_users":
        limit = clamp_int(args.get("limit"), 50, 1, 100)
        r = _slack_api("users.list", params={"limit": limit})
        return [
            {
                "id": u.get("id"),
                "name": u.get("name"),
                "real_name": u.get("real_name"),
                "display_name": (u.get("profile") or {}).get("display_name"),
                "is_bot": u.get("is_bot"),
            }
            for u in (r.get("members") or [])
            if not u.get("deleted")
        ]

    if name == "slack_post_message":
        ch = _resolve_channel(args)
        text = str(args.get("text") or "").strip()
        if not text:
            raise ValueError("text is required")
        r = _slack_api("chat.postMessage", method="POST", body={"channel": ch, "text": text})
        return {"ok": True, "channel": r.get("channel"), "ts": r.get("ts")}

    if name == "slack_reply_thread":
        ch = _resolve_channel(args)
        ts = str(args.get("thread_ts") or "").strip()
        text = str(args.get("text") or "").strip()
        r = _slack_api(
            "chat.postMessage",
            method="POST",
            body={"channel": ch, "thread_ts": ts, "text": text},
        )
        return {"ok": True, "channel": r.get("channel"), "ts": r.get("ts")}

    if name == "slack_add_reaction":
        ch = _resolve_channel(args)
        ts = str(args.get("timestamp") or "").strip()
        emoji = str(args.get("name") or "").strip().strip(":")
        _slack_api("reactions.add", method="POST", body={"channel": ch, "timestamp": ts, "name": emoji})
        return {"ok": True, "channel": ch, "timestamp": ts, "emoji": emoji}

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-slack", TOOLS, _call_tool)
