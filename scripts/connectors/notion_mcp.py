#!/usr/bin/env python3
"""Zero-dependency Notion REST API MCP connector for Modesty."""
from __future__ import annotations

import os
from typing import Any

from _mcp_common import (
    clamp_int,
    http_json_request,
    run_mcp_server,
    tool_spec,
    truncate_text,
    validate_path_segment,
)

NOTION_API_BASE = "https://api.notion.com/v1"


def _api_key() -> str:
    key = os.environ.get("NOTION_API_KEY", "").strip()
    if not key:
        raise RuntimeError(
            "NOTION_API_KEY is not set (configure the Notion connector in Modesty)"
        )
    return key


def _notion_version() -> str:
    return (os.environ.get("NOTION_VERSION") or "2022-06-28").strip()


def _notion_request(
    method: str,
    path: str,
    *,
    params: dict[str, Any] | None = None,
    body: Any = None,
) -> Any:
    return http_json_request(
        method,
        f"{NOTION_API_BASE}{path}",
        headers={
            "Authorization": f"Bearer {_api_key()}",
            "Notion-Version": _notion_version(),
        },
        params=params,
        json_body=body,
    )


def _rich_text_plain(items: list[dict[str, Any]] | None) -> str:
    return "".join(str(x.get("plain_text") or "") for x in (items or []))


def _extract_title(obj: dict[str, Any]) -> str:
    if obj.get("object") == "database":
        return _rich_text_plain(obj.get("title"))
    props = obj.get("properties") or {}
    for prop in props.values():
        if isinstance(prop, dict) and prop.get("type") == "title":
            return _rich_text_plain(prop.get("title"))
    return ""


def _paragraph_blocks(markdown_text: str) -> list[dict[str, Any]]:
    blocks: list[dict[str, Any]] = []
    for para in str(markdown_text or "").split("\n\n"):
        cleaned = para.strip()
        if not cleaned:
            continue
        blocks.append(
            {
                "object": "block",
                "type": "paragraph",
                "paragraph": {
                    "rich_text": [{"type": "text", "text": {"content": cleaned[:1900]}}]
                },
            }
        )
    return blocks[:50]


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "notion_whoami",
        "Verify the Notion integration token and return bot identity.",
        read_only=True,
    ),
    tool_spec(
        "notion_search",
        "Search Notion pages and databases shared with this integration.",
        properties={
            "query": {"type": "string", "description": "Search text."},
            "filter_object": {"type": "string", "description": "Optional 'page' or 'database'."},
            "limit": {"type": "integer", "description": "Max items (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "notion_get_page",
        "Get metadata and properties for a Notion page ID.",
        properties={
            "page_id": {"type": "string", "description": "Notion page UUID."},
        },
        required=["page_id"],
        read_only=True,
    ),
    tool_spec(
        "notion_get_block_children",
        "Read child blocks (text content) of a Notion page or block.",
        properties={
            "block_id": {"type": "string", "description": "Notion page or block UUID."},
            "limit": {"type": "integer", "description": "Max blocks (1-100, default 50).", "default": 50},
        },
        required=["block_id"],
        read_only=True,
    ),
    tool_spec(
        "notion_query_database",
        "Query rows in a Notion database.",
        properties={
            "database_id": {"type": "string", "description": "Notion database UUID."},
            "filter": {"type": "object", "description": "Optional Notion filter JSON object."},
            "limit": {"type": "integer", "description": "Max rows (1-50, default 20).", "default": 20},
        },
        required=["database_id"],
        read_only=True,
    ),
    tool_spec(
        "notion_create_page",
        "Create a new Notion page inside a parent page or database.",
        properties={
            "parent_id": {"type": "string", "description": "Parent page_id or database_id."},
            "parent_type": {
                "type": "string",
                "description": "'page_id' or 'database_id' (default page_id).",
                "default": "page_id",
            },
            "title": {"type": "string", "description": "Page title."},
            "content": {"type": "string", "description": "Optional plain-text/paragraph content."},
        },
        required=["parent_id", "title"],
        read_only=False,
    ),
    tool_spec(
        "notion_append_blocks",
        "Append paragraph text blocks to a Notion page or block.",
        properties={
            "block_id": {"type": "string", "description": "Target page or block UUID."},
            "content": {"type": "string", "description": "Text to append (paragraphs separated by blank lines)."},
        },
        required=["block_id", "content"],
        read_only=False,
    ),
    tool_spec(
        "notion_update_page",
        "Update properties or archive status of a Notion page.",
        properties={
            "page_id": {"type": "string", "description": "Notion page UUID."},
            "properties": {"type": "object", "description": "Notion properties patch object."},
            "archived": {"type": "boolean", "description": "Set true to archive or false to restore."},
        },
        required=["page_id"],
        read_only=False,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "notion_whoami":
        u = _notion_request("GET", "/users/me")
        return {
            "id": u.get("id"),
            "name": u.get("name"),
            "type": u.get("type"),
            "workspace": ((u.get("bot") or {}).get("workspace_name")),
        }

    if name == "notion_search":
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        body: dict[str, Any] = {"page_size": limit}
        if args.get("query"):
            body["query"] = str(args["query"])
        if args.get("filter_object") in ("page", "database"):
            body["filter"] = {"property": "object", "value": args["filter_object"]}
        resp = _notion_request("POST", "/search", body=body)
        return [
            {
                "id": item.get("id"),
                "object": item.get("object"),
                "title": _extract_title(item),
                "url": item.get("url"),
                "last_edited_time": item.get("last_edited_time"),
            }
            for item in (resp.get("results") or [])
        ]

    if name == "notion_get_page":
        pid = validate_path_segment(args.get("page_id"), "page_id")
        p = _notion_request("GET", f"/pages/{pid}")
        return {
            "id": p.get("id"),
            "title": _extract_title(p),
            "url": p.get("url"),
            "archived": p.get("archived"),
            "last_edited_time": p.get("last_edited_time"),
            "properties": p.get("properties"),
        }

    if name == "notion_get_block_children":
        bid = validate_path_segment(args.get("block_id"), "block_id")
        limit = clamp_int(args.get("limit"), 50, 1, 100)
        resp = _notion_request("GET", f"/blocks/{bid}/children", params={"page_size": limit})
        lines: list[dict[str, Any]] = []
        for blk in resp.get("results") or []:
            btype = blk.get("type") or ""
            inner = blk.get(btype) if isinstance(blk.get(btype), dict) else {}
            text = _rich_text_plain(inner.get("rich_text"))
            lines.append({"id": blk.get("id"), "type": btype, "text": truncate_text(text, 1000)})
        return lines

    if name == "notion_query_database":
        db_id = validate_path_segment(args.get("database_id"), "database_id")
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        body = {"page_size": limit}
        if isinstance(args.get("filter"), dict):
            body["filter"] = args["filter"]
        resp = _notion_request("POST", f"/databases/{db_id}/query", body=body)
        return [
            {
                "id": row.get("id"),
                "title": _extract_title(row),
                "url": row.get("url"),
                "last_edited_time": row.get("last_edited_time"),
            }
            for row in (resp.get("results") or [])
        ]

    if name == "notion_create_page":
        parent_id = validate_path_segment(args.get("parent_id"), "parent_id")
        ptype = str(args.get("parent_type") or "page_id").strip()
        if ptype not in ("page_id", "database_id"):
            raise ValueError("parent_type must be 'page_id' or 'database_id'")
        title = str(args.get("title") or "").strip()
        body: dict[str, Any] = {
            "parent": {ptype: parent_id},
            "properties": {
                "title": {"title": [{"text": {"content": title}}]}
            },
        }
        if args.get("content"):
            body["children"] = _paragraph_blocks(str(args["content"]))
        res = _notion_request("POST", "/pages", body=body)
        return {"id": res.get("id"), "url": res.get("url")}

    if name == "notion_append_blocks":
        bid = validate_path_segment(args.get("block_id"), "block_id")
        blocks = _paragraph_blocks(str(args.get("content") or ""))
        if not blocks:
            raise ValueError("content cannot be empty")
        res = _notion_request("PATCH", f"/blocks/{bid}/children", body={"children": blocks})
        return {"appended": len(res.get("results") or []), "block_id": bid}

    if name == "notion_update_page":
        pid = validate_path_segment(args.get("page_id"), "page_id")
        body = {}
        if isinstance(args.get("properties"), dict):
            body["properties"] = args["properties"]
        if args.get("archived") is not None:
            body["archived"] = bool(args["archived"])
        res = _notion_request("PATCH", f"/pages/{pid}", body=body)
        return {"id": res.get("id"), "url": res.get("url"), "archived": res.get("archived")}

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-notion", TOOLS, _call_tool)
