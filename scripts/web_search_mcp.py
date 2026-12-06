#!/usr/bin/env python3
"""Zero-dependency MCP stdio bridge for Modesty web search.

Combines DuckDuckGo instant answers with Wikipedia search for reliable
factual lookup without requiring API keys.
"""
from __future__ import annotations

from html.parser import HTMLParser
import json
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
from typing import Any

USER_AGENT = "Modesty-WebSearch/1.0 (local-agent)"
MAX_HTTP_BYTES = 2 * 1024 * 1024  # 2 MiB cap


class _NoRedirectHandler(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


_OPENER = urllib.request.build_opener(_NoRedirectHandler())

TOOLS: list[dict[str, Any]] = [
    {
        "name": "web_search",
        "description": (
            "Search the web for factual information. Returns DuckDuckGo "
            "instant answers (abstract/answer/definition) plus Wikipedia "
            "search results. Use for factual lookups, definitions, news "
            "summaries, and general knowledge."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Search query string.",
                },
                "limit": {
                    "type": "integer",
                    "description": "Max Wikipedia results to return (default 5, max 10).",
                    "default": 5,
                },
            },
            "required": ["query"],
            "additionalProperties": False,
        },
    },
]


def _http_get(url: str, timeout: int = 12) -> str:
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    try:
        with _OPENER.open(req, timeout=timeout) as resp:
            if getattr(resp, "status", 200) != 200:
                return ""
            return resp.read(MAX_HTTP_BYTES).decode("utf-8", errors="replace")
    except Exception:
        return ""


def _ddg_instant(query: str) -> dict[str, Any]:
    url = "https://api.duckduckgo.com/?q=" + urllib.parse.quote(query) + "&format=json&no_html=1"
    raw = _http_get(url)
    if not raw:
        return {}
    try:
        d = json.loads(raw)
    except Exception:
        return {}
    out: dict[str, Any] = {}
    if d.get("Answer"):
        out["answer"] = d["Answer"]
    if d.get("AbstractText"):
        out["abstract"] = d["AbstractText"]
        out["abstract_source"] = d.get("AbstractSource", "")
        out["abstract_url"] = d.get("AbstractURL", "")
    if d.get("Definition"):
        out["definition"] = d["Definition"]
        out["definition_source"] = d.get("DefinitionSource", "")
    related = []
    for t in d.get("RelatedTopics", [])[:5]:
        if isinstance(t, dict) and t.get("Text"):
            related.append(t["Text"])
    if related:
        out["related"] = related
    return out


class _DdgLiteParser(HTMLParser):
    """Streaming HTML parser for DuckDuckGo Lite results (avoids fragile multi-regex zipping)."""

    def __init__(self, limit: int) -> None:
        super().__init__(convert_charrefs=True)
        self.limit = limit
        self.results: list[dict[str, str]] = []
        self._in_link = False
        self._in_snippet = False
        self._cur_href = ""
        self._buf: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        if len(self.results) >= self.limit and not self._in_snippet:
            return
        attr_map = {k.lower(): (v or "") for k, v in attrs}
        classes = set(attr_map.get("class", "").split())
        if tag == "a" and "result-link" in classes and len(self.results) < self.limit:
            self._in_link = True
            self._cur_href = attr_map.get("href", "")
            self._buf = []
        elif tag == "td" and "result-snippet" in classes and self.results and not self.results[-1]["snippet"]:
            self._in_snippet = True
            self._buf = []

    def handle_data(self, data: str) -> None:
        if self._in_link or self._in_snippet:
            self._buf.append(data)

    def handle_endtag(self, tag: str) -> None:
        if tag == "a" and self._in_link:
            self._in_link = False
            title = " ".join("".join(self._buf).split())
            real_url = ""
            h = self._cur_href.strip()
            if h:
                parsed = urllib.parse.urlparse(h)
                qs = urllib.parse.parse_qs(parsed.query)
                if "uddg" in qs and qs["uddg"]:
                    real_url = qs["uddg"][0]
                elif parsed.scheme in {"http", "https"}:
                    real_url = h
            self.results.append({"title": title, "snippet": "", "url": real_url})
            self._buf = []
            self._cur_href = ""
        elif tag == "td" and self._in_snippet:
            self._in_snippet = False
            if self.results:
                self.results[-1]["snippet"] = " ".join("".join(self._buf).split())[:300]
            self._buf = []


def _ddg_lite_search(query: str, limit: int) -> list[dict[str, str]]:
    url = "https://lite.duckduckgo.com/lite/?q=" + urllib.parse.quote(query)
    raw = _http_get(url)
    if not raw:
        return []
    parser = _DdgLiteParser(limit)
    try:
        parser.feed(raw)
        parser.close()
    except Exception:
        pass
    return parser.results[:limit]


def _wikipedia_search(query: str, limit: int) -> list[dict[str, str]]:
    url = (
        "https://en.wikipedia.org/w/api.php?action=query&list=search"
        "&srsearch=" + urllib.parse.quote(query)
        + "&format=json&srlimit=" + str(min(limit, 10))
    )
    raw = _http_get(url)
    if not raw:
        return []
    try:
        d = json.loads(raw)
    except Exception:
        return []
    results = []
    for r in d.get("query", {}).get("search", []):
        snippet = re.sub(r"<[^>]+>", "", r.get("snippet", ""))
        results.append({"title": r.get("title", ""), "snippet": snippet[:300]})
    return results


def _call_tool(name: str, args: dict[str, Any]) -> dict[str, Any]:
    if name == "web_search":
        query = str(args.get("query", "")).strip()
        if not query:
            raise ValueError("query is required")
        limit = max(1, min(int(args.get("limit", 5) or 5), 10))
        ddg = _ddg_instant(query)
        wiki = _wikipedia_search(query, limit)
        lite = _ddg_lite_search(query, limit)
        return {
            "query": query,
            "instant_answer": ddg,
            "web_results": lite,
            "wikipedia_results": wiki,
        }
    raise ValueError(f"Unknown tool: {name}")


def _send(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def main() -> None:
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except Exception:
            continue
        msg_id = msg.get("id")
        method = msg.get("method")
        params = msg.get("params") or {}
        if msg_id is None:
            continue
        try:
            if method == "initialize":
                _send({
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "modesty-web-search", "version": "1.0.0"},
                    },
                })
            elif method == "tools/list":
                _send({"jsonrpc": "2.0", "id": msg_id, "result": {"tools": TOOLS}})
            elif method == "tools/call":
                tool_name = str(params.get("name", ""))
                tool_args = params.get("arguments") or {}
                out = _call_tool(tool_name, tool_args)
                _send({
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "content": [
                            {"type": "text", "text": json.dumps(out, indent=2, ensure_ascii=False)}
                        ]
                    },
                })
            else:
                _send({
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "error": {"code": -32601, "message": f"Method not found: {method}"},
                })
        except Exception as exc:
            _send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "error": {"code": -32000, "message": str(exc)},
            })


if __name__ == "__main__":
    main()
