#!/usr/bin/env python3
"""Zero-dependency Cloudflare API v4 MCP connector for Modesty."""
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

CF_API_BASE = "https://api.cloudflare.com/client/v4"


def _token() -> str:
    tok = os.environ.get("CLOUDFLARE_API_TOKEN", "").strip()
    if not tok:
        raise RuntimeError(
            "CLOUDFLARE_API_TOKEN is not set (configure the Cloudflare connector in Modesty)"
        )
    return tok


def _cf_request(
    method: str,
    path: str,
    *,
    params: dict[str, Any] | None = None,
    body: Any = None,
) -> Any:
    resp = http_json_request(
        method,
        f"{CF_API_BASE}{path}",
        headers={"Authorization": f"Bearer {_token()}"},
        params=params,
        json_body=body,
    )
    if isinstance(resp, dict) and resp.get("success") is False:
        errs = resp.get("errors") or []
        msg = "; ".join(str(e.get("message", e)) for e in errs) or "Cloudflare API error"
        raise RuntimeError(msg)
    return resp


def _resolve_account_id(args: dict[str, Any]) -> str:
    explicit = str(args.get("account_id") or os.environ.get("CLOUDFLARE_ACCOUNT_ID") or "").strip()
    if explicit:
        return validate_path_segment(explicit, "account_id")
    resp = _cf_request("GET", "/accounts", params={"per_page": 5})
    accounts = resp.get("result") or []
    if not accounts:
        raise RuntimeError("No Cloudflare account_id configured and none discovered from token")
    return validate_path_segment(accounts[0]["id"], "account_id")


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "cf_verify_token",
        "Verify the Cloudflare API token and return token status and expiration.",
        read_only=True,
    ),
    tool_spec(
        "cf_list_zones",
        "List Cloudflare DNS zones (domains) accessible to this token.",
        properties={
            "name": {"type": "string", "description": "Optional domain name filter (e.g. example.com)."},
            "limit": {"type": "integer", "description": "Max zones (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "cf_list_dns_records",
        "List DNS records in a Cloudflare zone.",
        properties={
            "zone_id": {"type": "string", "description": "Cloudflare Zone ID."},
            "record_type": {"type": "string", "description": "Optional record type (A, AAAA, CNAME, TXT, MX, etc.)."},
            "name": {"type": "string", "description": "Optional exact record name filter."},
            "limit": {"type": "integer", "description": "Max records (1-100, default 50).", "default": 50},
        },
        required=["zone_id"],
        read_only=True,
    ),
    tool_spec(
        "cf_list_workers",
        "List Cloudflare Workers scripts in the account.",
        properties={
            "account_id": {"type": "string", "description": "Optional Cloudflare Account ID (auto-discovered if omitted)."},
        },
        read_only=True,
    ),
    tool_spec(
        "cf_list_tunnels",
        "List Cloudflare Tunnels (cloudflared) in the account.",
        properties={
            "account_id": {"type": "string", "description": "Optional Cloudflare Account ID."},
            "name": {"type": "string", "description": "Optional tunnel name filter."},
        },
        read_only=True,
    ),
    tool_spec(
        "cf_list_kv_namespaces",
        "List Workers KV namespaces in the account.",
        properties={
            "account_id": {"type": "string", "description": "Optional Cloudflare Account ID."},
            "limit": {"type": "integer", "description": "Max namespaces (1-50, default 25).", "default": 25},
        },
        read_only=True,
    ),
    tool_spec(
        "cf_kv_get",
        "Read a value from a Cloudflare Workers KV namespace.",
        properties={
            "namespace_id": {"type": "string", "description": "KV Namespace ID."},
            "key": {"type": "string", "description": "KV key name."},
            "account_id": {"type": "string", "description": "Optional Cloudflare Account ID."},
        },
        required=["namespace_id", "key"],
        read_only=True,
    ),
    tool_spec(
        "cf_create_dns_record",
        "Create a DNS record in a Cloudflare zone.",
        properties={
            "zone_id": {"type": "string", "description": "Cloudflare Zone ID."},
            "record_type": {"type": "string", "description": "DNS type (A, AAAA, CNAME, TXT, MX, SRV, etc.)."},
            "name": {"type": "string", "description": "Record name (e.g. app.example.com)."},
            "content": {"type": "string", "description": "Record value/target."},
            "ttl": {"type": "integer", "description": "TTL in seconds (1 = Auto).", "default": 1},
            "proxied": {"type": "boolean", "description": "Proxy through Cloudflare orange cloud.", "default": False},
            "priority": {"type": "integer", "description": "Priority (for MX/SRV records)."},
        },
        required=["zone_id", "record_type", "name", "content"],
        read_only=False,
    ),
    tool_spec(
        "cf_update_dns_record",
        "Update an existing DNS record in a Cloudflare zone.",
        properties={
            "zone_id": {"type": "string", "description": "Cloudflare Zone ID."},
            "record_id": {"type": "string", "description": "DNS Record ID."},
            "record_type": {"type": "string", "description": "DNS type (A, AAAA, CNAME, TXT, MX, etc.)."},
            "name": {"type": "string", "description": "Record name."},
            "content": {"type": "string", "description": "Record content."},
            "ttl": {"type": "integer", "description": "TTL in seconds (1 = Auto).", "default": 1},
            "proxied": {"type": "boolean", "description": "Proxy through Cloudflare.", "default": False},
        },
        required=["zone_id", "record_id", "record_type", "name", "content"],
        read_only=False,
    ),
    tool_spec(
        "cf_delete_dns_record",
        "Delete a DNS record from a Cloudflare zone.",
        properties={
            "zone_id": {"type": "string", "description": "Cloudflare Zone ID."},
            "record_id": {"type": "string", "description": "DNS Record ID."},
        },
        required=["zone_id", "record_id"],
        read_only=False,
        destructive=True,
    ),
    tool_spec(
        "cf_purge_cache",
        "Purge cached URLs (or everything) for a Cloudflare zone.",
        properties={
            "zone_id": {"type": "string", "description": "Cloudflare Zone ID."},
            "files": {
                "type": "array",
                "items": {"type": "string"},
                "description": "Specific URLs to purge.",
            },
            "purge_everything": {
                "type": "boolean",
                "description": "Set true to purge all cached assets in the zone.",
                "default": False,
            },
        },
        required=["zone_id"],
        read_only=False,
    ),
    tool_spec(
        "cf_kv_put",
        "Write a key/value entry into a Cloudflare Workers KV namespace.",
        properties={
            "namespace_id": {"type": "string", "description": "KV Namespace ID."},
            "key": {"type": "string", "description": "KV key name."},
            "value": {"type": "string", "description": "String value to store."},
            "account_id": {"type": "string", "description": "Optional Cloudflare Account ID."},
        },
        required=["namespace_id", "key", "value"],
        read_only=False,
    ),
    tool_spec(
        "cf_kv_delete",
        "Delete a key from a Cloudflare Workers KV namespace.",
        properties={
            "namespace_id": {"type": "string", "description": "KV Namespace ID."},
            "key": {"type": "string", "description": "KV key name."},
            "account_id": {"type": "string", "description": "Optional Cloudflare Account ID."},
        },
        required=["namespace_id", "key"],
        read_only=False,
        destructive=True,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "cf_verify_token":
        resp = _cf_request("GET", "/user/tokens/verify")
        return resp.get("result", resp)

    if name == "cf_list_zones":
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        resp = _cf_request("GET", "/zones", params={"name": args.get("name"), "per_page": limit})
        return [
            {
                "id": z.get("id"),
                "name": z.get("name"),
                "status": z.get("status"),
                "plan": (z.get("plan") or {}).get("name"),
                "account_id": (z.get("account") or {}).get("id"),
            }
            for z in (resp.get("result") or [])
        ]

    if name == "cf_list_dns_records":
        zone_id = validate_path_segment(args.get("zone_id"), "zone_id")
        limit = clamp_int(args.get("limit"), 50, 1, 100)
        resp = _cf_request(
            "GET",
            f"/zones/{zone_id}/dns_records",
            params={"type": args.get("record_type"), "name": args.get("name"), "per_page": limit},
        )
        return [
            {
                "id": r.get("id"),
                "type": r.get("type"),
                "name": r.get("name"),
                "content": r.get("content"),
                "proxied": r.get("proxied"),
                "ttl": r.get("ttl"),
            }
            for r in (resp.get("result") or [])
        ]

    if name == "cf_list_workers":
        acct = _resolve_account_id(args)
        resp = _cf_request("GET", f"/accounts/{acct}/workers/scripts")
        return [
            {
                "id": w.get("id"),
                "modified_on": w.get("modified_on"),
                "etag": w.get("etag"),
            }
            for w in (resp.get("result") or [])
        ]

    if name == "cf_list_tunnels":
        acct = _resolve_account_id(args)
        resp = _cf_request(
            "GET",
            f"/accounts/{acct}/cfd_tunnel",
            params={"name": args.get("name"), "is_deleted": "false"},
        )
        return [
            {
                "id": t.get("id"),
                "name": t.get("name"),
                "status": t.get("status"),
                "created_at": t.get("created_at"),
                "connections": len(t.get("connections") or []),
            }
            for t in (resp.get("result") or [])
        ]

    if name == "cf_list_kv_namespaces":
        acct = _resolve_account_id(args)
        limit = clamp_int(args.get("limit"), 25, 1, 50)
        resp = _cf_request("GET", f"/accounts/{acct}/storage/kv/namespaces", params={"per_page": limit})
        return resp.get("result") or []

    if name == "cf_kv_get":
        acct = _resolve_account_id(args)
        ns = validate_path_segment(args.get("namespace_id"), "namespace_id")
        key = validate_path_segment(args.get("key"), "key")
        resp = http_json_request(
            "GET",
            f"{CF_API_BASE}/accounts/{acct}/storage/kv/namespaces/{ns}/values/{key}",
            headers={"Authorization": f"Bearer {_token()}"},
        )
        text = resp["text"] if isinstance(resp, dict) and "text" in resp else str(resp)
        return {"namespace_id": ns, "key": key, "value": truncate_text(text, 12000)}

    if name == "cf_create_dns_record":
        zone_id = validate_path_segment(args.get("zone_id"), "zone_id")
        payload: dict[str, Any] = {
            "type": str(args.get("record_type", "")).strip().upper(),
            "name": str(args.get("name", "")).strip(),
            "content": str(args.get("content", "")).strip(),
            "ttl": clamp_int(args.get("ttl"), 1, 1, 86400),
            "proxied": bool(args.get("proxied", False)),
        }
        if args.get("priority") is not None:
            payload["priority"] = clamp_int(args.get("priority"), 10, 0, 65535)
        resp = _cf_request("POST", f"/zones/{zone_id}/dns_records", body=payload)
        return resp.get("result", resp)

    if name == "cf_update_dns_record":
        zone_id = validate_path_segment(args.get("zone_id"), "zone_id")
        rec_id = validate_path_segment(args.get("record_id"), "record_id")
        payload = {
            "type": str(args.get("record_type", "")).strip().upper(),
            "name": str(args.get("name", "")).strip(),
            "content": str(args.get("content", "")).strip(),
            "ttl": clamp_int(args.get("ttl"), 1, 1, 86400),
            "proxied": bool(args.get("proxied", False)),
        }
        resp = _cf_request("PUT", f"/zones/{zone_id}/dns_records/{rec_id}", body=payload)
        return resp.get("result", resp)

    if name == "cf_delete_dns_record":
        zone_id = validate_path_segment(args.get("zone_id"), "zone_id")
        rec_id = validate_path_segment(args.get("record_id"), "record_id")
        resp = _cf_request("DELETE", f"/zones/{zone_id}/dns_records/{rec_id}")
        return resp.get("result", resp)

    if name == "cf_purge_cache":
        zone_id = validate_path_segment(args.get("zone_id"), "zone_id")
        files = args.get("files") or []
        purge_all = bool(args.get("purge_everything", False))
        if purge_all:
            body: dict[str, Any] = {"purge_everything": True}
        elif files:
            body = {"files": [str(u) for u in files[:30]]}
        else:
            raise ValueError("provide either 'files' (list of URLs) or 'purge_everything=true'")
        resp = _cf_request("POST", f"/zones/{zone_id}/purge_cache", body=body)
        return resp.get("result", resp)

    if name == "cf_kv_put":
        acct = _resolve_account_id(args)
        ns = validate_path_segment(args.get("namespace_id"), "namespace_id")
        key = validate_path_segment(args.get("key"), "key")
        val = str(args.get("value") or "")
        # Cloudflare KV PUT expects raw text body; use JSON-safe form via standard request
        import urllib.request
        import ssl
        from _mcp_common import _NoRedirect

        req = urllib.request.Request(
            f"{CF_API_BASE}/accounts/{acct}/storage/kv/namespaces/{ns}/values/{key}",
            data=val.encode("utf-8"),
            headers={
                "Authorization": f"Bearer {_token()}",
                "Content-Type": "text/plain; charset=utf-8",
            },
            method="PUT",
        )
        opener = urllib.request.build_opener(
            _NoRedirect(), urllib.request.HTTPSHandler(context=ssl.create_default_context())
        )
        with opener.open(req, timeout=20) as resp:
            return {"ok": resp.status in (200, 201), "namespace_id": ns, "key": key}

    if name == "cf_kv_delete":
        acct = _resolve_account_id(args)
        ns = validate_path_segment(args.get("namespace_id"), "namespace_id")
        key = validate_path_segment(args.get("key"), "key")
        resp = _cf_request("DELETE", f"/accounts/{acct}/storage/kv/namespaces/{ns}/values/{key}")
        return resp.get("result", resp)

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-cloudflare", TOOLS, _call_tool)
