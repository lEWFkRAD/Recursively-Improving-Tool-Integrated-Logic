#!/usr/bin/env python3
"""Zero-dependency GitHub REST API v3 MCP connector for Modesty."""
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


def _api_base() -> str:
    return (os.environ.get("GITHUB_API_URL") or "https://api.github.com").strip().rstrip("/")


def _token() -> str:
    tok = os.environ.get("GITHUB_TOKEN", "").strip()
    if not tok:
        raise RuntimeError(
            "GITHUB_TOKEN is not set (configure the GitHub connector in Modesty)"
        )
    return tok


def _gh_request(
    method: str,
    path: str,
    *,
    params: dict[str, Any] | None = None,
    body: Any = None,
) -> Any:
    return http_json_request(
        method,
        f"{_api_base()}{path}",
        headers={
            "Authorization": f"Bearer {_token()}",
            "Accept": "application/vnd.github+json",
            "X-GitHub-Api-Version": "2022-11-28",
        },
        params=params,
        json_body=body,
    )


def _split_repo(args: dict[str, Any]) -> tuple[str, str]:
    repo = str(args.get("repo") or "").strip()
    owner = str(args.get("owner") or os.environ.get("GITHUB_DEFAULT_OWNER") or "").strip()
    if "/" in repo:
        o, r = repo.split("/", 1)
        return validate_path_segment(o, "owner"), validate_path_segment(r, "repo")
    if not owner or not repo:
        raise ValueError("provide 'repo' as 'owner/name' (or both 'owner' and 'repo')")
    return validate_path_segment(owner, "owner"), validate_path_segment(repo, "repo")


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "gh_whoami",
        "Verify the GitHub token and return the authenticated user profile.",
        read_only=True,
    ),
    tool_spec(
        "gh_list_repos",
        "List repositories for the authenticated user or a specific owner/org.",
        properties={
            "owner": {"type": "string", "description": "Optional user or org login (defaults to authenticated user)."},
            "limit": {"type": "integer", "description": "Max repos (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "gh_get_repo",
        "Get repository metadata (stars, default branch, open issues, visibility).",
        properties={
            "repo": {"type": "string", "description": "Repository in 'owner/name' format (or name if default owner set)."},
            "owner": {"type": "string", "description": "Optional owner if 'repo' omits owner."},
        },
        required=["repo"],
        read_only=True,
    ),
    tool_spec(
        "gh_list_issues",
        "List issues in a GitHub repository.",
        properties={
            "repo": {"type": "string", "description": "Repository ('owner/name')."},
            "owner": {"type": "string", "description": "Optional owner."},
            "state": {"type": "string", "description": "open, closed, or all (default open).", "default": "open"},
            "labels": {"type": "string", "description": "Optional comma-separated label names."},
            "limit": {"type": "integer", "description": "Max issues (1-50, default 20).", "default": 20},
        },
        required=["repo"],
        read_only=True,
    ),
    tool_spec(
        "gh_get_issue",
        "Get details and comments for a specific GitHub issue.",
        properties={
            "repo": {"type": "string", "description": "Repository ('owner/name')."},
            "owner": {"type": "string", "description": "Optional owner."},
            "number": {"type": "integer", "description": "Issue number."},
        },
        required=["repo", "number"],
        read_only=True,
    ),
    tool_spec(
        "gh_list_prs",
        "List pull requests in a GitHub repository.",
        properties={
            "repo": {"type": "string", "description": "Repository ('owner/name')."},
            "owner": {"type": "string", "description": "Optional owner."},
            "state": {"type": "string", "description": "open, closed, or all (default open).", "default": "open"},
            "limit": {"type": "integer", "description": "Max PRs (1-50, default 20).", "default": 20},
        },
        required=["repo"],
        read_only=True,
    ),
    tool_spec(
        "gh_get_pr",
        "Get details for a specific pull request.",
        properties={
            "repo": {"type": "string", "description": "Repository ('owner/name')."},
            "owner": {"type": "string", "description": "Optional owner."},
            "number": {"type": "integer", "description": "Pull request number."},
        },
        required=["repo", "number"],
        read_only=True,
    ),
    tool_spec(
        "gh_list_workflow_runs",
        "List recent GitHub Actions workflow runs for a repository.",
        properties={
            "repo": {"type": "string", "description": "Repository ('owner/name')."},
            "owner": {"type": "string", "description": "Optional owner."},
            "branch": {"type": "string", "description": "Optional branch filter."},
            "limit": {"type": "integer", "description": "Max runs (1-30, default 15).", "default": 15},
        },
        required=["repo"],
        read_only=True,
    ),
    tool_spec(
        "gh_search_code",
        "Search code across GitHub repositories accessible to the token.",
        properties={
            "query": {"type": "string", "description": "GitHub code search query (e.g. 'foo repo:owner/name')."},
            "limit": {"type": "integer", "description": "Max matches (1-30, default 15).", "default": 15},
        },
        required=["query"],
        read_only=True,
    ),
    tool_spec(
        "gh_create_issue",
        "Create a new issue in a GitHub repository.",
        properties={
            "repo": {"type": "string", "description": "Repository ('owner/name')."},
            "owner": {"type": "string", "description": "Optional owner."},
            "title": {"type": "string", "description": "Issue title."},
            "body": {"type": "string", "description": "Issue Markdown body."},
            "labels": {"type": "array", "items": {"type": "string"}, "description": "Optional labels."},
        },
        required=["repo", "title"],
        read_only=False,
    ),
    tool_spec(
        "gh_comment_issue",
        "Post a comment on a GitHub issue or pull request.",
        properties={
            "repo": {"type": "string", "description": "Repository ('owner/name')."},
            "owner": {"type": "string", "description": "Optional owner."},
            "number": {"type": "integer", "description": "Issue or PR number."},
            "body": {"type": "string", "description": "Comment Markdown text."},
        },
        required=["repo", "number", "body"],
        read_only=False,
    ),
    tool_spec(
        "gh_create_pr",
        "Open a new pull request in a GitHub repository.",
        properties={
            "repo": {"type": "string", "description": "Repository ('owner/name')."},
            "owner": {"type": "string", "description": "Optional owner."},
            "title": {"type": "string", "description": "Pull request title."},
            "head": {"type": "string", "description": "Source branch name."},
            "base": {"type": "string", "description": "Target branch name (e.g. main).", "default": "main"},
            "body": {"type": "string", "description": "Pull request description."},
            "draft": {"type": "boolean", "description": "Create as draft PR.", "default": False},
        },
        required=["repo", "title", "head"],
        read_only=False,
    ),
    tool_spec(
        "gh_trigger_workflow",
        "Trigger a GitHub Actions workflow_dispatch event.",
        properties={
            "repo": {"type": "string", "description": "Repository ('owner/name')."},
            "owner": {"type": "string", "description": "Optional owner."},
            "workflow_id": {"type": "string", "description": "Workflow filename (e.g. ci.yml) or numeric ID."},
            "ref": {"type": "string", "description": "Git branch or tag ref (default main).", "default": "main"},
            "inputs": {"type": "object", "description": "Optional workflow_dispatch inputs."},
        },
        required=["repo", "workflow_id"],
        read_only=False,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "gh_whoami":
        u = _gh_request("GET", "/user")
        return {
            "login": u.get("login"),
            "name": u.get("name"),
            "email": u.get("email"),
            "html_url": u.get("html_url"),
        }

    if name == "gh_list_repos":
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        owner = str(args.get("owner") or "").strip()
        if owner:
            safe_owner = validate_path_segment(owner, "owner")
            items = _gh_request("GET", f"/users/{safe_owner}/repos", params={"sort": "updated", "per_page": limit})
        else:
            items = _gh_request("GET", "/user/repos", params={"sort": "updated", "per_page": limit})
        return [
            {
                "full_name": r.get("full_name"),
                "private": r.get("private"),
                "default_branch": r.get("default_branch"),
                "open_issues_count": r.get("open_issues_count"),
                "updated_at": r.get("updated_at"),
                "html_url": r.get("html_url"),
            }
            for r in (items if isinstance(items, list) else [])
        ]

    if name == "gh_get_repo":
        owner, repo = _split_repo(args)
        r = _gh_request("GET", f"/repos/{owner}/{repo}")
        return {
            "full_name": r.get("full_name"),
            "description": r.get("description"),
            "private": r.get("private"),
            "default_branch": r.get("default_branch"),
            "stargazers_count": r.get("stargazers_count"),
            "open_issues_count": r.get("open_issues_count"),
            "html_url": r.get("html_url"),
        }

    if name == "gh_list_issues":
        owner, repo = _split_repo(args)
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        items = _gh_request(
            "GET",
            f"/repos/{owner}/{repo}/issues",
            params={"state": args.get("state") or "open", "labels": args.get("labels"), "per_page": limit},
        )
        return [
            {
                "number": i.get("number"),
                "title": i.get("title"),
                "state": i.get("state"),
                "is_pr": "pull_request" in i,
                "user": (i.get("user") or {}).get("login"),
                "labels": [lb.get("name") for lb in (i.get("labels") or [])],
                "html_url": i.get("html_url"),
            }
            for i in (items if isinstance(items, list) else [])
        ]

    if name == "gh_get_issue":
        owner, repo = _split_repo(args)
        num = clamp_int(args.get("number"), 1, 1, 10_000_000)
        issue = _gh_request("GET", f"/repos/{owner}/{repo}/issues/{num}")
        comments = _gh_request("GET", f"/repos/{owner}/{repo}/issues/{num}/comments", params={"per_page": 20})
        return {
            "number": issue.get("number"),
            "title": issue.get("title"),
            "state": issue.get("state"),
            "user": (issue.get("user") or {}).get("login"),
            "body": truncate_text(str(issue.get("body") or ""), 6000),
            "html_url": issue.get("html_url"),
            "comments": [
                {
                    "user": (c.get("user") or {}).get("login"),
                    "created_at": c.get("created_at"),
                    "body": truncate_text(str(c.get("body") or ""), 1500),
                }
                for c in (comments if isinstance(comments, list) else [])
            ],
        }

    if name == "gh_list_prs":
        owner, repo = _split_repo(args)
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        items = _gh_request(
            "GET",
            f"/repos/{owner}/{repo}/pulls",
            params={"state": args.get("state") or "open", "per_page": limit},
        )
        return [
            {
                "number": p.get("number"),
                "title": p.get("title"),
                "state": p.get("state"),
                "draft": p.get("draft"),
                "user": (p.get("user") or {}).get("login"),
                "head": (p.get("head") or {}).get("ref"),
                "base": (p.get("base") or {}).get("ref"),
                "html_url": p.get("html_url"),
            }
            for p in (items if isinstance(items, list) else [])
        ]

    if name == "gh_get_pr":
        owner, repo = _split_repo(args)
        num = clamp_int(args.get("number"), 1, 1, 10_000_000)
        p = _gh_request("GET", f"/repos/{owner}/{repo}/pulls/{num}")
        return {
            "number": p.get("number"),
            "title": p.get("title"),
            "state": p.get("state"),
            "draft": p.get("draft"),
            "merged": p.get("merged"),
            "mergeable": p.get("mergeable"),
            "head": (p.get("head") or {}).get("ref"),
            "base": (p.get("base") or {}).get("ref"),
            "changed_files": p.get("changed_files"),
            "additions": p.get("additions"),
            "deletions": p.get("deletions"),
            "body": truncate_text(str(p.get("body") or ""), 6000),
            "html_url": p.get("html_url"),
        }

    if name == "gh_list_workflow_runs":
        owner, repo = _split_repo(args)
        limit = clamp_int(args.get("limit"), 15, 1, 30)
        resp = _gh_request(
            "GET",
            f"/repos/{owner}/{repo}/actions/runs",
            params={"branch": args.get("branch"), "per_page": limit},
        )
        return [
            {
                "id": r.get("id"),
                "name": r.get("name"),
                "head_branch": r.get("head_branch"),
                "status": r.get("status"),
                "conclusion": r.get("conclusion"),
                "created_at": r.get("created_at"),
                "html_url": r.get("html_url"),
            }
            for r in (resp.get("workflow_runs") or [])
        ]

    if name == "gh_search_code":
        q = str(args.get("query") or "").strip()
        if not q:
            raise ValueError("query is required")
        limit = clamp_int(args.get("limit"), 15, 1, 30)
        resp = _gh_request("GET", "/search/code", params={"q": q, "per_page": limit})
        return [
            {
                "repository": (i.get("repository") or {}).get("full_name"),
                "path": i.get("path"),
                "html_url": i.get("html_url"),
            }
            for i in (resp.get("items") or [])
        ]

    if name == "gh_create_issue":
        owner, repo = _split_repo(args)
        payload: dict[str, Any] = {
            "title": str(args.get("title") or "").strip(),
            "body": str(args.get("body") or ""),
        }
        if args.get("labels"):
            payload["labels"] = [str(x) for x in args["labels"]]
        res = _gh_request("POST", f"/repos/{owner}/{repo}/issues", body=payload)
        return {"number": res.get("number"), "html_url": res.get("html_url"), "state": res.get("state")}

    if name == "gh_comment_issue":
        owner, repo = _split_repo(args)
        num = clamp_int(args.get("number"), 1, 1, 10_000_000)
        res = _gh_request(
            "POST",
            f"/repos/{owner}/{repo}/issues/{num}/comments",
            body={"body": str(args.get("body") or "")},
        )
        return {"id": res.get("id"), "html_url": res.get("html_url")}

    if name == "gh_create_pr":
        owner, repo = _split_repo(args)
        res = _gh_request(
            "POST",
            f"/repos/{owner}/{repo}/pulls",
            body={
                "title": str(args.get("title") or "").strip(),
                "head": str(args.get("head") or "").strip(),
                "base": str(args.get("base") or "main").strip(),
                "body": str(args.get("body") or ""),
                "draft": bool(args.get("draft", False)),
            },
        )
        return {"number": res.get("number"), "html_url": res.get("html_url"), "state": res.get("state")}

    if name == "gh_trigger_workflow":
        owner, repo = _split_repo(args)
        wf = validate_path_segment(args.get("workflow_id"), "workflow_id")
        body: dict[str, Any] = {"ref": str(args.get("ref") or "main").strip()}
        if isinstance(args.get("inputs"), dict):
            body["inputs"] = args["inputs"]
        _gh_request("POST", f"/repos/{owner}/{repo}/actions/workflows/{wf}/dispatches", body=body)
        return {"dispatched": True, "repo": f"{owner}/{repo}", "workflow_id": wf, "ref": body["ref"]}

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-github", TOOLS, _call_tool)
