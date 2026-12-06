#!/usr/bin/env python3
"""Readability-to-Markdown HTML and PDF extractor for Modesty web tools.

Reads raw bytes from stdin (or --file <path>) and emits JSON:
{
  "title": str,
  "content_markdown": str,
  "char_count": int,
  "truncated": bool,
  "extractor": "bs4+html2text" | "pymupdf" | "pypdf" | "plain"
}
"""
from __future__ import annotations

import argparse
import io
import json
import re
import sys
from pathlib import Path
from typing import Any
from urllib.parse import urljoin, urlparse

from bs4 import BeautifulSoup, Comment, Tag
import html2text

MAX_INPUT_BYTES = 25 * 1024 * 1024  # 25 MiB cap

_STRIP_TAGS = {
    "script",
    "style",
    "noscript",
    "svg",
    "nav",
    "header",
    "footer",
    "aside",
    "iframe",
    "canvas",
    "template",
}

_STRIP_ROLES = {"banner", "navigation", "contentinfo", "complementary"}

_NOISE_ATTR_RE = re.compile(
    r"(?:^|[\s_\-])(cookie|consent|navbar|footer|sidebar|advert|ad-slot|ad-banner|promo-banner|newsletter-popup)",
    re.IGNORECASE,
)

_PROTECTED_TAGS = {"html", "body", "main", "article"}

_MULTI_BLANK_RE = re.compile(r"\n{3,}")
_HTML_SNIFF_RE = re.compile(
    r"^\s*(?:<!doctype\s+html|<html\b|<head\b|<body\b|<article\b|<main\b|<div\b|<p\b|<h[1-6]\b)",
    re.IGNORECASE,
)


def _decode_bytes(raw: bytes, content_type: str = "") -> str:
    """Decode raw bytes using charset from content-type or UTF-8 fallback."""
    m = re.search(r"charset=([^\s;\"']+)", content_type or "", re.IGNORECASE)
    encodings: list[str] = []
    if m:
        encodings.append(m.group(1).strip())
    encodings.extend(["utf-8", "latin-1"])
    for enc in encodings:
        try:
            return raw.decode(enc)
        except (LookupError, UnicodeDecodeError):
            continue
    return raw.decode("utf-8", errors="replace")


def _is_pdf(raw: bytes, content_type: str = "", url: str = "") -> bool:
    ct = (content_type or "").lower()
    if "application/pdf" in ct or "application/x-pdf" in ct:
        return True
    head = raw[:16].lstrip(b"\xef\xbb\xbf \t\r\n")
    if head.startswith(b"%PDF-"):
        return True
    if url:
        parsed = urlparse(url)
        if parsed.path.lower().endswith(".pdf") and head.startswith(b"%PDF"):
            return True
    return False


def _is_html(raw: bytes, content_type: str = "") -> bool:
    ct = (content_type or "").lower()
    if "text/html" in ct or "application/xhtml" in ct:
        return True
    if ct and any(
        tok in ct
        for tok in ("text/plain", "application/json", "text/markdown", "text/csv", "application/xml")
    ):
        return False
    sample = raw[:2048].decode("utf-8", errors="ignore")
    return bool(_HTML_SNIFF_RE.search(sample))


def _fallback_title(url: str) -> str:
    if not url:
        return ""
    parsed = urlparse(url)
    stem = Path(parsed.path).name
    return stem or parsed.netloc or url


def _truncate_markdown(text: str, max_chars: int) -> tuple[str, bool]:
    text = text.strip()
    if max_chars <= 0:
        return "", bool(text)
    if len(text) <= max_chars:
        return text, False
    # Try to cut cleanly on a paragraph or line boundary when possible.
    cut = text[:max_chars]
    last_para = cut.rfind("\n\n")
    if last_para > int(max_chars * 0.7):
        cut = cut[:last_para]
    else:
        last_nl = cut.rfind("\n")
        if last_nl > int(max_chars * 0.8):
            cut = cut[:last_nl]
    return cut.rstrip(), True


def _extract_pdf(raw: bytes, url: str = "", max_chars: int = 16000, max_pages: int = 200) -> tuple[str, str, str]:
    """Extract page-numbered text from PDF bytes using pymupdf with pypdf fallback.

    Stops early once `max_pages` or `2 * max_chars` characters have been collected to avoid
    burning CPU/RAM on huge PDFs.
    """
    title = ""
    pages_out: list[str] = []
    char_budget = max(max_chars * 2, 4096)

    # Primary: PyMuPDF (`import pymupdf`, avoiding deprecated `fitz` warning)
    pymupdf_mod = None
    try:
        import pymupdf as _pm  # type: ignore

        pymupdf_mod = _pm
    except ImportError:
        try:
            import fitz as _pm  # type: ignore

            pymupdf_mod = _pm
        except ImportError:
            pymupdf_mod = None

    if pymupdf_mod is not None:
        try:
            total_chars = 0
            with pymupdf_mod.open(stream=raw, filetype="pdf") as doc:
                meta = doc.metadata or {}
                title = (meta.get("title") or "").strip()
                for idx, page in enumerate(doc, start=1):
                    if idx > max_pages or total_chars >= char_budget:
                        break
                    page_text = (page.get_text("text") or "").strip()
                    if page_text:
                        block = f"## Page {idx}\n\n{page_text}"
                        pages_out.append(block)
                        total_chars += len(block) + 2
            content = "\n\n".join(pages_out)
            content = _MULTI_BLANK_RE.sub("\n\n", content).strip()
            return title or _fallback_title(url), content, "pymupdf"
        except Exception:
            # Fall through to pypdf if pymupdf fails on a malformed stream
            pages_out = []

    # Fallback: pypdf
    try:
        from pypdf import PdfReader  # type: ignore

        reader = PdfReader(io.BytesIO(raw))
        meta = reader.metadata
        if meta and getattr(meta, "title", None):
            title = str(meta.title).strip()
        total_chars = 0
        for idx, page in enumerate(reader.pages, start=1):
            if idx > max_pages or total_chars >= char_budget:
                break
            page_text = (page.extract_text() or "").strip()
            if page_text:
                block = f"## Page {idx}\n\n{page_text}"
                pages_out.append(block)
                total_chars += len(block) + 2
        content = "\n\n".join(pages_out)
        content = _MULTI_BLANK_RE.sub("\n\n", content).strip()
        return title or _fallback_title(url), content, "pypdf"
    except Exception as exc:
        raise RuntimeError(f"Failed to extract PDF: {exc}") from exc


def _element_is_noise(tag: Tag) -> bool:
    if tag.name in _PROTECTED_TAGS:
        return False
    attrs = tag.attrs
    if not attrs:
        return False

    role = attrs.get("role")
    if isinstance(role, str) and role.strip().lower() in _STRIP_ROLES:
        return True

    if attrs.get("aria-hidden") == "true" and tag.name not in {"pre", "code"}:
        # Only drop aria-hidden containers if they don't hold substantial prose
        if len(tag.get_text(" ", strip=True)) < 120:
            return True

    if attrs.get("hidden") is not None:
        return True

    style_raw = str(attrs.get("style") or "")
    if style_raw:
        style_norm = re.sub(r"\s+", "", style_raw.lower())
        if any(
            pat in style_norm
            for pat in ("display:none", "visibility:hidden", "opacity:0;", "font-size:0")
        ) or style_norm.endswith("opacity:0"):
            if tag.find(["article", "main"]) is None:
                return True

    id_val = attrs.get("id") or ""
    classes = attrs.get("class") or []
    class_str = " ".join(classes) if isinstance(classes, list) else str(classes)
    combined = f"{id_val} {class_str}".strip()
    if combined and _NOISE_ATTR_RE.search(combined):
        # Guard against stripping a page wrapper that mentions e.g. "has-sidebar"
        if tag.find(["article", "main"]) is not None:
            return False
        return True
    return False


def _select_main_content(soup: BeautifulSoup) -> Tag:
    """Choose the primary content container: <article>, <main>, [role=main], or highest prose block."""
    # Prefer semantic containers if they carry meaningful text
    semantic_candidates: list[Tag] = []
    for selector in ("article", "main", '[role="main"]'):
        for el in soup.select(selector):
            text_len = len(el.get_text(" ", strip=True))
            if text_len >= 80:
                semantic_candidates.append(el)

    if semantic_candidates:
        # Pick the candidate with the highest paragraph/text density score
        def _semantic_score(el: Tag) -> float:
            p_len = sum(len(p.get_text(" ", strip=True)) for p in el.find_all(["p", "li", "pre", "td"]))
            total_len = len(el.get_text(" ", strip=True))
            # Slightly prefer <article> over generic <main> when comparable
            bonus = 1.1 if el.name == "article" else 1.0
            return (p_len * 1.5 + total_len) * bonus

        return max(semantic_candidates, key=_semantic_score)

    body = soup.body if soup.body is not None else soup

    # Score block candidates by paragraph density minus link clutter
    best_el: Tag = body
    best_score = 0.0
    for cand in body.find_all(["div", "section"]):
        paragraphs = cand.find_all("p", recursive=True)
        if not paragraphs:
            continue
        p_text_len = sum(len(p.get_text(" ", strip=True)) for p in paragraphs)
        if p_text_len < 120:
            continue
        total_len = max(len(cand.get_text(" ", strip=True)), 1)
        link_len = sum(len(a.get_text(" ", strip=True)) for a in cand.find_all("a"))
        link_density = link_len / total_len
        if link_density > 0.6:
            continue
        score = p_text_len * (1.0 - link_density * 0.7) + len(paragraphs) * 25.0
        # Prefer more specific container when scores are nearly tied
        if score > best_score * 1.02:
            best_score = score
            best_el = cand

    return best_el


def _resolve_urls(root: Tag, base_url: str) -> None:
    for a in root.find_all("a", href=True):
        href = str(a["href"]).strip()
        low = re.sub(r"[\x00-\x20]+", "", href).lower()
        if low.startswith(("javascript:", "data:", "vbscript:")):
            del a["href"]
            continue
        if not base_url or not href or low.startswith(("#", "mailto:", "tel:")):
            continue
        a["href"] = urljoin(base_url, href)


def _normalize_code_blocks(markdown: str) -> str:
    """Convert html2text [code]...[/code] markers into clean fenced ``` blocks in O(N) time."""
    out: list[str] = []
    pos = 0
    open_tok = "[code]"
    close_tok = "[/code]"
    n = len(markdown)
    while pos < n:
        start = markdown.find(open_tok, pos)
        if start == -1:
            out.append(markdown[pos:])
            break
        end = markdown.find(close_tok, start + len(open_tok))
        if end == -1:
            out.append(markdown[pos:])
            break
        out.append(markdown[pos:start])
        body = markdown[start + len(open_tok) : end]
        if body.startswith("\n"):
            body = body[1:]
        if body.endswith("\n"):
            body = body[:-1]
        lines = body.splitlines()
        dedented = [ln[4:] if ln.startswith("    ") else ln for ln in lines]
        cleaned = "\n".join(dedented).strip()
        out.append(f"\n```\n{cleaned}\n```\n")
        pos = end + len(close_tok)
    return _MULTI_BLANK_RE.sub("\n\n", "".join(out)).strip()


def _extract_html(raw: bytes, content_type: str = "", url: str = "") -> tuple[str, str, str]:
    html_text = _decode_bytes(raw, content_type)
    try:
        soup = BeautifulSoup(html_text, "lxml")
    except Exception:
        soup = BeautifulSoup(html_text, "html.parser")

    # Extract title before stripping
    title = ""
    if soup.title and soup.title.string:
        title = soup.title.string.strip()
    if not title:
        og = soup.find("meta", attrs={"property": "og:title"})
        if isinstance(og, Tag) and og.get("content"):
            title = str(og["content"]).strip()

    # Remove HTML comments
    for comment in soup.find_all(string=lambda s: isinstance(s, Comment)):
        comment.extract()

    # Remove unwanted tags
    for tag in list(soup.find_all(_STRIP_TAGS)):
        tag.decompose()

    # Remove cookie banners / navigation / sidebar / advert elements
    to_remove: list[Tag] = []
    for tag in soup.find_all(True):
        if isinstance(tag, Tag) and tag.attrs is not None and _element_is_noise(tag):
            to_remove.append(tag)
    for tag in to_remove:
        if tag.attrs is not None:
            tag.decompose()

    main_el = _select_main_content(soup)

    if not title:
        h1 = main_el.find("h1")
        if h1:
            title = h1.get_text(" ", strip=True)
    if not title:
        title = _fallback_title(url)

    _resolve_urls(main_el, url)

    converter = html2text.HTML2Text()
    converter.body_width = 0
    converter.ignore_links = False
    converter.ignore_images = True
    converter.ignore_emphasis = False
    converter.ignore_tables = False
    converter.protect_links = False
    converter.unicode_snob = True
    converter.mark_code = True
    converter.single_line_break = False

    markdown = converter.handle(str(main_el))
    markdown = _normalize_code_blocks(markdown)
    return title, markdown, "bs4+html2text"


def extract_bytes(
    raw: bytes,
    *,
    content_type: str = "",
    url: str = "",
    max_chars: int = 16000,
) -> dict[str, Any]:
    """Extract clean Markdown from raw HTML, PDF, or plain-text bytes."""
    if _is_pdf(raw, content_type=content_type, url=url):
        title, content, extractor = _extract_pdf(raw, url=url, max_chars=max_chars)
    elif _is_html(raw, content_type=content_type):
        title, content, extractor = _extract_html(raw, content_type=content_type, url=url)
    else:
        title = _fallback_title(url)
        content = _MULTI_BLANK_RE.sub("\n\n", _decode_bytes(raw, content_type)).strip()
        extractor = "plain"

    content, truncated = _truncate_markdown(content, max_chars)
    return {
        "title": title,
        "content_markdown": content,
        "char_count": len(content),
        "truncated": truncated,
        "extractor": extractor,
    }


def extract_clean_markdown(html: str, *, base_url: str = "", max_chars: int = 16000) -> str:
    """Convenience wrapper returning extracted Markdown string for an HTML document."""
    res = extract_bytes(
        (html or "").encode("utf-8", errors="replace"),
        content_type="text/html; charset=utf-8",
        url=base_url,
        max_chars=max_chars,
    )
    return str(res.get("content_markdown") or "")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Extract clean Readability Markdown or PDF text to JSON."
    )
    parser.add_argument("--file", dest="file_path", default="", help="Optional input file path (defaults to stdin).")
    parser.add_argument("--content-type", dest="content_type", default="", help="HTTP Content-Type header value.")
    parser.add_argument("--url", dest="url", default="", help="Source URL for relative link resolution and title fallback.")
    parser.add_argument("--max-chars", dest="max_chars", type=int, default=16000, help="Maximum characters to emit.")
    args = parser.parse_args(argv)

    if args.file_path:
        with Path(args.file_path).open("rb") as fh:
            raw = fh.read(MAX_INPUT_BYTES)
    else:
        raw = sys.stdin.buffer.read(MAX_INPUT_BYTES)

    result = extract_bytes(
        raw,
        content_type=args.content_type,
        url=args.url,
        max_chars=args.max_chars,
    )
    sys.stdout.write(json.dumps(result, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
