#!/usr/bin/env python3
"""Zero-dependency Linear GraphQL API MCP connector for Modesty."""
from __future__ import annotations

import os
from typing import Any

from _mcp_common import clamp_int, http_json_request, run_mcp_server, tool_spec, truncate_text

LINEAR_API_URL = "https://api.linear.app/graphql"


def _api_key() -> str:
    key = os.environ.get("LINEAR_API_KEY", "").strip()
    if not key:
        raise RuntimeError(
            "LINEAR_API_KEY is not set (configure the Linear connector in Modesty)"
        )
    return key


def _gql(query: str, variables: dict[str, Any] | None = None) -> dict[str, Any]:
    resp = http_json_request(
        "POST",
        LINEAR_API_URL,
        headers={"Authorization": _api_key()},
        json_body={"query": query, "variables": variables or {}},
    )
    if isinstance(resp, dict) and resp.get("errors"):
        msgs = "; ".join(str(e.get("message", e)) for e in resp["errors"])
        raise RuntimeError(f"Linear GraphQL error: {msgs}")
    return resp.get("data") or {}


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "linear_whoami",
        "Verify the Linear API key and return the authenticated viewer profile.",
        read_only=True,
    ),
    tool_spec(
        "linear_list_teams",
        "List Linear teams and their keys/IDs.",
        read_only=True,
    ),
    tool_spec(
        "linear_list_issues",
        "List recent Linear issues, optionally filtered by team key.",
        properties={
            "team_key": {"type": "string", "description": "Optional team key (e.g. ENG)."},
            "limit": {"type": "integer", "description": "Max issues (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "linear_get_issue",
        "Get full details and recent comments for a Linear issue by ID or identifier (e.g. ENG-123).",
        properties={
            "issue_id": {"type": "string", "description": "Issue UUID or identifier (e.g. ENG-123)."},
        },
        required=["issue_id"],
        read_only=True,
    ),
    tool_spec(
        "linear_search_issues",
        "Search Linear issues by query string.",
        properties={
            "query": {"type": "string", "description": "Search query."},
            "limit": {"type": "integer", "description": "Max issues (1-30, default 15).", "default": 15},
        },
        required=["query"],
        read_only=True,
    ),
    tool_spec(
        "linear_list_projects",
        "List Linear projects.",
        properties={
            "limit": {"type": "integer", "description": "Max projects (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "linear_create_issue",
        "Create a new Linear issue.",
        properties={
            "team_id": {"type": "string", "description": "Linear team UUID (use linear_list_teams to find)."},
            "title": {"type": "string", "description": "Issue title."},
            "description": {"type": "string", "description": "Issue Markdown description."},
            "priority": {"type": "integer", "description": "0=None, 1=Urgent, 2=High, 3=Medium, 4=Low."},
        },
        required=["team_id", "title"],
        read_only=False,
    ),
    tool_spec(
        "linear_update_issue",
        "Update a Linear issue's title, description, priority, or stateId.",
        properties={
            "issue_id": {"type": "string", "description": "Linear issue UUID."},
            "title": {"type": "string", "description": "New title."},
            "description": {"type": "string", "description": "New description."},
            "priority": {"type": "integer", "description": "0=None, 1=Urgent, 2=High, 3=Medium, 4=Low."},
            "state_id": {"type": "string", "description": "Workflow state UUID."},
        },
        required=["issue_id"],
        read_only=False,
    ),
    tool_spec(
        "linear_add_comment",
        "Add a comment to a Linear issue.",
        properties={
            "issue_id": {"type": "string", "description": "Linear issue UUID."},
            "body": {"type": "string", "description": "Comment Markdown body."},
        },
        required=["issue_id", "body"],
        read_only=False,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "linear_whoami":
        data = _gql("query { viewer { id name email organization { id name urlKey } } }")
        return data.get("viewer")

    if name == "linear_list_teams":
        data = _gql("query { teams { nodes { id key name } } }")
        return (data.get("teams") or {}).get("nodes") or []

    if name == "linear_list_issues":
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        team_key = str(args.get("team_key") or os.environ.get("LINEAR_DEFAULT_TEAM") or "").strip()
        if team_key:
            q = """
            query($first: Int!, $teamKey: String!) {
              issues(first: $first, filter: { team: { key: { eq: $teamKey } } }) {
                nodes { id identifier title priority url state { name } assignee { name } updatedAt }
              }
            }"""
            data = _gql(q, {"first": limit, "teamKey": team_key})
        else:
            q = """
            query($first: Int!) {
              issues(first: $first) {
                nodes { id identifier title priority url state { name } assignee { name } updatedAt }
              }
            }"""
            data = _gql(q, {"first": limit})
        return (data.get("issues") or {}).get("nodes") or []

    if name == "linear_get_issue":
        issue_id = str(args.get("issue_id") or "").strip()
        if not issue_id:
            raise ValueError("issue_id is required")
        q = """
        query($id: String!) {
          issue(id: $id) {
            id identifier title description priority url
            state { id name }
            assignee { name email }
            comments(first: 15) { nodes { body createdAt user { name } } }
          }
        }"""
        issue = _gql(q, {"id": issue_id}).get("issue")
        if issue and issue.get("description"):
            issue["description"] = truncate_text(str(issue["description"]), 6000)
        return issue

    if name == "linear_search_issues":
        query = str(args.get("query") or "").strip()
        if not query:
            raise ValueError("query is required")
        limit = clamp_int(args.get("limit"), 15, 1, 30)
        q = """
        query($term: String!, $first: Int!) {
          searchIssues(term: $term, first: $first) {
            nodes { id identifier title priority url state { name } assignee { name } }
          }
        }"""
        data = _gql(q, {"term": query, "first": limit})
        return (data.get("searchIssues") or {}).get("nodes") or []

    if name == "linear_list_projects":
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        q = """
        query($first: Int!) {
          projects(first: $first) {
            nodes { id name state progress targetDate url }
          }
        }"""
        data = _gql(q, {"first": limit})
        return (data.get("projects") or {}).get("nodes") or []

    if name == "linear_create_issue":
        inp: dict[str, Any] = {
            "teamId": str(args.get("team_id") or "").strip(),
            "title": str(args.get("title") or "").strip(),
        }
        if args.get("description") is not None:
            inp["description"] = str(args["description"])
        if args.get("priority") is not None:
            inp["priority"] = clamp_int(args.get("priority"), 0, 0, 4)
        q = """
        mutation($input: IssueCreateInput!) {
          issueCreate(input: $input) {
            success
            issue { id identifier title url }
          }
        }"""
        return _gql(q, {"input": inp}).get("issueCreate")

    if name == "linear_update_issue":
        issue_id = str(args.get("issue_id") or "").strip()
        inp = {}
        if args.get("title") is not None:
            inp["title"] = str(args["title"])
        if args.get("description") is not None:
            inp["description"] = str(args["description"])
        if args.get("priority") is not None:
            inp["priority"] = clamp_int(args.get("priority"), 0, 0, 4)
        if args.get("state_id") is not None:
            inp["stateId"] = str(args["state_id"])
        q = """
        mutation($id: String!, $input: IssueUpdateInput!) {
          issueUpdate(id: $id, input: $input) {
            success
            issue { id identifier title url state { name } }
          }
        }"""
        return _gql(q, {"id": issue_id, "input": inp}).get("issueUpdate")

    if name == "linear_add_comment":
        q = """
        mutation($input: CommentCreateInput!) {
          commentCreate(input: $input) {
            success
            comment { id body createdAt }
          }
        }"""
        return _gql(
            q,
            {"input": {"issueId": str(args.get("issue_id") or "").strip(), "body": str(args.get("body") or "")}},
        ).get("commentCreate")

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-linear", TOOLS, _call_tool)
