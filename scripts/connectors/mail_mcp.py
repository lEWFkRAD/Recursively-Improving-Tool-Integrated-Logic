#!/usr/bin/env python3
"""Zero-dependency Mail (IMAP + SMTP) MCP connector for Modesty.

Works with Gmail (App Passwords), Fastmail, iCloud Mail, Outlook/M365, Proton Bridge,
and any standard IMAP/SMTP mail server. All read operations use BODY.PEEK so reading
mail never mutates unread flags.
"""
from __future__ import annotations

import email
import email.header
import email.message
import email.policy
import email.utils
import imaplib
import os
import re
import smtplib
import ssl
import time
from typing import Any

from _mcp_common import clamp_int, run_mcp_server, tool_spec, truncate_text

_UID_RE = re.compile(r"^[0-9]{1,20}$")
_CRLF_RE = re.compile(r"[\r\n\x00]")
_DRAFTS_CANDIDATES = ("Drafts", "[Gmail]/Drafts", "INBOX.Drafts")


def _cfg() -> dict[str, Any]:
    imap_host = os.environ.get("MAIL_IMAP_HOST", "").strip()
    imap_port = clamp_int(os.environ.get("MAIL_IMAP_PORT", "993"), 993, 1, 65535)
    smtp_host = os.environ.get("MAIL_SMTP_HOST", "").strip()
    smtp_port = clamp_int(os.environ.get("MAIL_SMTP_PORT", "587"), 587, 1, 65535)
    smtp_security = os.environ.get("MAIL_SMTP_SECURITY", "starttls").strip().lower()
    if smtp_security not in ("starttls", "ssl"):
        smtp_security = "starttls"
    username = os.environ.get("MAIL_USERNAME", "").strip()
    password = os.environ.get("MAIL_PASSWORD", "")
    from_addr = os.environ.get("MAIL_FROM", "").strip() or username
    return {
        "imap_host": imap_host,
        "imap_port": imap_port,
        "smtp_host": smtp_host,
        "smtp_port": smtp_port,
        "smtp_security": smtp_security,
        "username": username,
        "password": password,
        "from_addr": from_addr,
    }


def _sanitize_header(value: str, field: str) -> str:
    cleaned = str(value or "").strip()
    if _CRLF_RE.search(cleaned):
        raise ValueError(f"invalid {field}: CR/LF/NUL characters are not permitted in email headers")
    return cleaned


def _validate_uid(uid: Any) -> str:
    cleaned = str(uid or "").strip()
    if not _UID_RE.fullmatch(cleaned):
        raise ValueError(f"invalid message uid: {uid!r}")
    return cleaned


def _quote_mailbox(folder: str) -> str:
    cleaned = _sanitize_header(folder or "INBOX", "folder")
    escaped = cleaned.replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'


def _decode_mime_header(raw: Any) -> str:
    if raw is None:
        return ""
    try:
        return str(email.header.make_header(email.header.decode_header(str(raw))))
    except Exception:
        return str(raw)


def _extract_body(msg: email.message.Message, max_chars: int = 8000) -> tuple[str, list[str]]:
    text_parts: list[str] = []
    html_parts: list[str] = []
    attachments: list[str] = []

    if msg.is_multipart():
        for part in msg.walk():
            ctype = (part.get_content_type() or "").lower()
            disp = (part.get_content_disposition() or "").lower()
            fname = part.get_filename()
            if fname or disp == "attachment":
                attachments.append(_decode_mime_header(fname) or f"attachment ({ctype})")
                continue
            if ctype not in ("text/plain", "text/html"):
                continue
            payload = part.get_payload(decode=True)
            if not payload:
                continue
            charset = part.get_content_charset() or "utf-8"
            try:
                decoded = payload.decode(charset, errors="replace")
            except LookupError:
                decoded = payload.decode("utf-8", errors="replace")
            if ctype == "text/plain":
                text_parts.append(decoded)
            else:
                html_parts.append(decoded)
    else:
        payload = msg.get_payload(decode=True)
        if payload:
            charset = msg.get_content_charset() or "utf-8"
            try:
                decoded = payload.decode(charset, errors="replace")
            except LookupError:
                decoded = payload.decode("utf-8", errors="replace")
            if (msg.get_content_type() or "").lower() == "text/html":
                html_parts.append(decoded)
            else:
                text_parts.append(decoded)

    if text_parts:
        body = "\n".join(text_parts).strip()
    elif html_parts:
        raw_html = "\n".join(html_parts)
        body = re.sub(r"<style[^>]*>.*?</style>", " ", raw_html, flags=re.S | re.I)
        body = re.sub(r"<script[^>]*>.*?</script>", " ", body, flags=re.S | re.I)
        body = re.sub(r"<[^>]+>", " ", body)
        body = re.sub(r"\s+", " ", body).strip()
    else:
        body = ""

    return truncate_text(body, max_chars), attachments


def _connect_imap(cfg: dict[str, Any]) -> imaplib.IMAP4_SSL:
    if not cfg["imap_host"]:
        raise RuntimeError("MAIL_IMAP_HOST is not configured")
    if not cfg["username"] or not cfg["password"]:
        raise RuntimeError("MAIL_USERNAME and MAIL_PASSWORD (vault secret) are required")
    ctx = ssl.create_default_context()
    conn = imaplib.IMAP4_SSL(cfg["imap_host"], cfg["imap_port"], ssl_context=ctx, timeout=20)
    conn.login(cfg["username"], cfg["password"])
    return conn


def _connect_smtp(cfg: dict[str, Any]) -> smtplib.SMTP:
    if not cfg["smtp_host"]:
        raise RuntimeError("MAIL_SMTP_HOST is not configured")
    if not cfg["username"] or not cfg["password"]:
        raise RuntimeError("MAIL_USERNAME and MAIL_PASSWORD (vault secret) are required")
    ctx = ssl.create_default_context()
    if cfg["smtp_security"] == "ssl" or cfg["smtp_port"] == 465:
        server: smtplib.SMTP = smtplib.SMTP_SSL(
            cfg["smtp_host"], cfg["smtp_port"], timeout=20, context=ctx
        )
    else:
        server = smtplib.SMTP(cfg["smtp_host"], cfg["smtp_port"], timeout=20)
        server.ehlo()
        server.starttls(context=ctx)
        server.ehlo()
    server.login(cfg["username"], cfg["password"])
    return server


def _fetch_headers_for_uids(conn: imaplib.IMAP4_SSL, uids: list[str]) -> list[dict[str, Any]]:
    if not uids:
        return []
    uid_set = ",".join(uids)
    typ, data = conn.uid(
        "FETCH",
        uid_set,
        "(FLAGS INTERNALDATE BODY.PEEK[HEADER.FIELDS (FROM TO SUBJECT DATE MESSAGE-ID)])",
    )
    if typ != "OK" or not data:
        return []
    messages: list[dict[str, Any]] = []
    for item in data:
        if not isinstance(item, tuple) or len(item) < 2:
            continue
        meta = item[0].decode("utf-8", errors="replace") if isinstance(item[0], bytes) else str(item[0])
        uid_m = re.search(r"UID\s+(\d+)", meta)
        uid_val = uid_m.group(1) if uid_m else ""
        flags_m = re.search(r"FLAGS\s+\(([^)]*)\)", meta)
        flags = flags_m.group(1).split() if flags_m and flags_m.group(1).strip() else []
        parsed = email.message_from_bytes(item[1], policy=email.policy.default)
        messages.append(
            {
                "uid": uid_val,
                "from": _decode_mime_header(parsed.get("From")),
                "to": _decode_mime_header(parsed.get("To")),
                "subject": _decode_mime_header(parsed.get("Subject")),
                "date": _decode_mime_header(parsed.get("Date")),
                "message_id": _decode_mime_header(parsed.get("Message-ID")),
                "unread": "\\Seen" not in flags,
                "flags": flags,
            }
        )
    # Newest first
    messages.sort(key=lambda m: int(m["uid"]) if m["uid"].isdigit() else 0, reverse=True)
    return messages


def _parse_address_list(raw: Any, field: str) -> list[str]:
    if raw is None:
        return []
    if isinstance(raw, list):
        items = [_sanitize_header(str(x), field) for x in raw if str(x).strip()]
    else:
        items = [_sanitize_header(part, field) for part in str(raw).split(",") if part.strip()]
    for addr in items:
        if "@" not in addr:
            raise ValueError(f"invalid email address in {field}: {addr!r}")
    return items


def _build_email(
    from_addr: str,
    to_addrs: list[str],
    subject: str,
    body: str,
    *,
    cc: list[str] | None = None,
    bcc: list[str] | None = None,
    in_reply_to: str | None = None,
    references: str | None = None,
) -> email.message.EmailMessage:
    if not to_addrs:
        raise ValueError("at least one recipient in 'to' is required")
    msg = email.message.EmailMessage()
    msg["From"] = _sanitize_header(from_addr, "from")
    msg["To"] = ", ".join(to_addrs)
    if cc:
        msg["Cc"] = ", ".join(cc)
    if bcc:
        msg["Bcc"] = ", ".join(bcc)
    msg["Subject"] = _sanitize_header(subject, "subject")
    msg["Date"] = email.utils.formatdate(localtime=True)
    if in_reply_to:
        msg["In-Reply-To"] = _sanitize_header(in_reply_to, "in_reply_to")
    if references:
        msg["References"] = _sanitize_header(references, "references")
    msg.set_content(str(body or ""))
    return msg


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "mail_check_connection",
        "Verify IMAP (and optionally SMTP) mail credentials and return mailbox status.",
        properties={
            "check_smtp": {
                "type": "boolean",
                "description": "Also test SMTP login (default true).",
                "default": True,
            }
        },
        read_only=True,
    ),
    tool_spec(
        "mail_list_folders",
        "List available IMAP folders/mailboxes.",
        read_only=True,
    ),
    tool_spec(
        "mail_list_messages",
        "List recent email headers in a folder (newest first) without marking them read.",
        properties={
            "folder": {"type": "string", "description": "IMAP folder (default INBOX).", "default": "INBOX"},
            "limit": {"type": "integer", "description": "Max messages to return (1-50, default 20).", "default": 20},
            "unread_only": {"type": "boolean", "description": "Only list UNSEEN messages.", "default": False},
        },
        read_only=True,
    ),
    tool_spec(
        "mail_search",
        "Search messages in a folder by sender, subject, text, or unread status (read-only).",
        properties={
            "folder": {"type": "string", "description": "IMAP folder (default INBOX).", "default": "INBOX"},
            "query": {"type": "string", "description": "Free-text search across message body & headers."},
            "from_addr": {"type": "string", "description": "Filter by sender substring."},
            "subject": {"type": "string", "description": "Filter by subject substring."},
            "unread_only": {"type": "boolean", "description": "Only return unread messages.", "default": False},
            "limit": {"type": "integer", "description": "Max results (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "mail_get_message",
        "Fetch full headers, text body, and attachment names for a message UID (does not mark read).",
        properties={
            "uid": {"type": "string", "description": "IMAP message UID."},
            "folder": {"type": "string", "description": "IMAP folder (default INBOX).", "default": "INBOX"},
            "max_chars": {"type": "integer", "description": "Body truncation limit (default 8000, max 32000).", "default": 8000},
        },
        required=["uid"],
        read_only=True,
    ),
    tool_spec(
        "mail_send",
        "Send an email via SMTP.",
        properties={
            "to": {"type": "string", "description": "Comma-separated recipient email address(es)."},
            "subject": {"type": "string", "description": "Email subject line."},
            "body": {"type": "string", "description": "Plain-text email body."},
            "cc": {"type": "string", "description": "Optional comma-separated CC addresses."},
            "bcc": {"type": "string", "description": "Optional comma-separated BCC addresses."},
        },
        required=["to", "subject", "body"],
        read_only=False,
    ),
    tool_spec(
        "mail_reply",
        "Reply to an existing email by UID (sets In-Reply-To and References headers).",
        properties={
            "uid": {"type": "string", "description": "IMAP UID of the message to reply to."},
            "body": {"type": "string", "description": "Plain-text reply body."},
            "folder": {"type": "string", "description": "IMAP folder (default INBOX).", "default": "INBOX"},
            "reply_all": {"type": "boolean", "description": "Include original Cc recipients.", "default": False},
        },
        required=["uid", "body"],
        read_only=False,
    ),
    tool_spec(
        "mail_create_draft",
        "Save an email draft in the IMAP Drafts folder without sending it.",
        properties={
            "to": {"type": "string", "description": "Comma-separated recipient email address(es)."},
            "subject": {"type": "string", "description": "Draft subject line."},
            "body": {"type": "string", "description": "Plain-text draft body."},
            "cc": {"type": "string", "description": "Optional comma-separated CC addresses."},
            "drafts_folder": {"type": "string", "description": "Optional Drafts folder override."},
        },
        required=["to", "subject", "body"],
        read_only=False,
    ),
    tool_spec(
        "mail_mark_read",
        "Mark a message as read or unread by UID.",
        properties={
            "uid": {"type": "string", "description": "IMAP message UID."},
            "folder": {"type": "string", "description": "IMAP folder (default INBOX).", "default": "INBOX"},
            "read": {"type": "boolean", "description": "True to mark read, False to mark unread.", "default": True},
        },
        required=["uid"],
        read_only=False,
    ),
    tool_spec(
        "mail_move_message",
        "Move a message by UID to another IMAP folder (e.g., Archive or Trash).",
        properties={
            "uid": {"type": "string", "description": "IMAP message UID."},
            "dest_folder": {"type": "string", "description": "Destination IMAP folder."},
            "source_folder": {"type": "string", "description": "Source IMAP folder (default INBOX).", "default": "INBOX"},
        },
        required=["uid", "dest_folder"],
        read_only=False,
    ),
]


def _imap_list_folder_names(conn: imaplib.IMAP4_SSL) -> list[str]:
    typ, raw_folders = conn.list()
    if typ != "OK" or not raw_folders:
        return []
    names: list[str] = []
    for entry in raw_folders:
        line = entry.decode("utf-8", errors="replace") if isinstance(entry, bytes) else str(entry)
        m = re.search(r'"([^"]+)"\s*$', line)
        if m:
            names.append(m.group(1))
        else:
            parts = line.rsplit(" ", 1)
            if parts:
                names.append(parts[-1].strip('"'))
    return names


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    cfg = _cfg()

    if name == "mail_check_connection":
        t0 = time.monotonic()
        with _connect_imap(cfg) as conn:
            typ, sel = conn.select("INBOX", readonly=True)
            inbox_count = int(sel[0].decode("utf-8", errors="replace")) if typ == "OK" and sel and sel[0] else 0
            folders = _imap_list_folder_names(conn)
        imap_ms = round((time.monotonic() - t0) * 1000, 1)
        result: dict[str, Any] = {
            "ok": True,
            "account": cfg["username"],
            "imap": {
                "host": cfg["imap_host"],
                "port": cfg["imap_port"],
                "inbox_messages": inbox_count,
                "folder_count": len(folders),
                "latency_ms": imap_ms,
            },
        }
        if args.get("check_smtp", True) and cfg["smtp_host"]:
            t1 = time.monotonic()
            with _connect_smtp(cfg) as smtp:
                smtp.noop()
            result["smtp"] = {
                "host": cfg["smtp_host"],
                "port": cfg["smtp_port"],
                "security": cfg["smtp_security"],
                "latency_ms": round((time.monotonic() - t1) * 1000, 1),
            }
        return result

    if name == "mail_list_folders":
        with _connect_imap(cfg) as conn:
            return {"folders": _imap_list_folder_names(conn)}

    if name == "mail_list_messages":
        folder = str(args.get("folder") or "INBOX").strip()
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        unread_only = bool(args.get("unread_only", False))
        criteria = "UNSEEN" if unread_only else "ALL"
        with _connect_imap(cfg) as conn:
            typ, _ = conn.select(_quote_mailbox(folder), readonly=True)
            if typ != "OK":
                raise RuntimeError(f"failed to open folder {folder!r}")
            typ, data = conn.uid("SEARCH", None, criteria)
            if typ != "OK" or not data or not data[0]:
                return {"folder": folder, "messages": []}
            all_uids = data[0].decode("utf-8", errors="replace").split()
            recent = all_uids[-limit:]
            return {
                "folder": folder,
                "total_matching": len(all_uids),
                "messages": _fetch_headers_for_uids(conn, recent),
            }

    if name == "mail_search":
        folder = str(args.get("folder") or "INBOX").strip()
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        terms: list[str] = []
        if args.get("unread_only"):
            terms.append("UNSEEN")
        if args.get("from_addr"):
            q = _sanitize_header(str(args["from_addr"]), "from_addr").replace('"', "")
            terms.extend(["FROM", f'"{q}"'])
        if args.get("subject"):
            q = _sanitize_header(str(args["subject"]), "subject").replace('"', "")
            terms.extend(["SUBJECT", f'"{q}"'])
        if args.get("query"):
            q = _sanitize_header(str(args["query"]), "query").replace('"', "")
            terms.extend(["TEXT", f'"{q}"'])
        if not terms:
            terms.append("ALL")
        with _connect_imap(cfg) as conn:
            typ, _ = conn.select(_quote_mailbox(folder), readonly=True)
            if typ != "OK":
                raise RuntimeError(f"failed to open folder {folder!r}")
            typ, data = conn.uid("SEARCH", None, *terms)
            if typ != "OK" or not data or not data[0]:
                return {"folder": folder, "total_matching": 0, "messages": []}
            all_uids = data[0].decode("utf-8", errors="replace").split()
            recent = all_uids[-limit:]
            return {
                "folder": folder,
                "total_matching": len(all_uids),
                "messages": _fetch_headers_for_uids(conn, recent),
            }

    if name == "mail_get_message":
        uid = _validate_uid(args.get("uid"))
        folder = str(args.get("folder") or "INBOX").strip()
        max_chars = clamp_int(args.get("max_chars"), 8000, 200, 32000)
        with _connect_imap(cfg) as conn:
            typ, _ = conn.select(_quote_mailbox(folder), readonly=True)
            if typ != "OK":
                raise RuntimeError(f"failed to open folder {folder!r}")
            typ, data = conn.uid("FETCH", uid, "(FLAGS BODY.PEEK[])")
            if typ != "OK" or not data:
                raise RuntimeError(f"message UID {uid} not found in {folder}")
            raw_bytes: bytes | None = None
            for item in data:
                if isinstance(item, tuple) and len(item) >= 2 and isinstance(item[1], bytes):
                    raw_bytes = item[1]
                    break
            if raw_bytes is None:
                raise RuntimeError(f"message UID {uid} had empty payload")
            parsed = email.message_from_bytes(raw_bytes, policy=email.policy.default)
            body, attachments = _extract_body(parsed, max_chars=max_chars)
            return {
                "uid": uid,
                "folder": folder,
                "from": _decode_mime_header(parsed.get("From")),
                "to": _decode_mime_header(parsed.get("To")),
                "cc": _decode_mime_header(parsed.get("Cc")),
                "subject": _decode_mime_header(parsed.get("Subject")),
                "date": _decode_mime_header(parsed.get("Date")),
                "message_id": _decode_mime_header(parsed.get("Message-ID")),
                "body": body,
                "attachments": attachments,
            }

    if name == "mail_send":
        to_addrs = _parse_address_list(args.get("to"), "to")
        cc_addrs = _parse_address_list(args.get("cc"), "cc")
        bcc_addrs = _parse_address_list(args.get("bcc"), "bcc")
        msg = _build_email(
            cfg["from_addr"],
            to_addrs,
            str(args.get("subject") or ""),
            str(args.get("body") or ""),
            cc=cc_addrs,
            bcc=bcc_addrs,
        )
        with _connect_smtp(cfg) as smtp:
            smtp.send_message(msg)
        return {
            "sent": True,
            "from": cfg["from_addr"],
            "to": to_addrs,
            "cc": cc_addrs,
            "subject": msg["Subject"],
        }

    if name == "mail_reply":
        uid = _validate_uid(args.get("uid"))
        folder = str(args.get("folder") or "INBOX").strip()
        reply_all = bool(args.get("reply_all", False))
        with _connect_imap(cfg) as conn:
            typ, _ = conn.select(_quote_mailbox(folder), readonly=True)
            if typ != "OK":
                raise RuntimeError(f"failed to open folder {folder!r}")
            typ, data = conn.uid("FETCH", uid, "(BODY.PEEK[HEADER])")
            raw_hdr = next((i[1] for i in (data or []) if isinstance(i, tuple) and len(i) >= 2), None)
            if not raw_hdr:
                raise RuntimeError(f"message UID {uid} not found")
            orig = email.message_from_bytes(raw_hdr, policy=email.policy.default)
        reply_to = _decode_mime_header(orig.get("Reply-To") or orig.get("From"))
        _, reply_email = email.utils.parseaddr(reply_to)
        if not reply_email:
            raise RuntimeError("could not determine reply recipient address")
        orig_subj = _decode_mime_header(orig.get("Subject"))
        subj = orig_subj if orig_subj.lower().startswith("re:") else f"Re: {orig_subj}"
        orig_mid = _decode_mime_header(orig.get("Message-ID")).strip()
        orig_refs = _decode_mime_header(orig.get("References")).strip()
        refs = f"{orig_refs} {orig_mid}".strip() if orig_mid else orig_refs
        cc_addrs: list[str] = []
        if reply_all and orig.get("Cc"):
            cc_addrs = [
                addr
                for _, addr in email.utils.getaddresses([_decode_mime_header(orig.get("Cc"))])
                if addr and addr.lower() != cfg["from_addr"].lower()
            ]
        msg = _build_email(
            cfg["from_addr"],
            [reply_email],
            subj,
            str(args.get("body") or ""),
            cc=cc_addrs,
            in_reply_to=orig_mid or None,
            references=refs or None,
        )
        with _connect_smtp(cfg) as smtp:
            smtp.send_message(msg)
        return {"sent": True, "in_reply_to_uid": uid, "to": [reply_email], "cc": cc_addrs, "subject": subj}

    if name == "mail_create_draft":
        to_addrs = _parse_address_list(args.get("to"), "to")
        cc_addrs = _parse_address_list(args.get("cc"), "cc")
        msg = _build_email(
            cfg["from_addr"],
            to_addrs,
            str(args.get("subject") or ""),
            str(args.get("body") or ""),
            cc=cc_addrs,
        )
        with _connect_imap(cfg) as conn:
            folders = _imap_list_folder_names(conn)
            target = str(args.get("drafts_folder") or "").strip()
            if not target:
                for cand in _DRAFTS_CANDIDATES:
                    if cand in folders:
                        target = cand
                        break
                if not target:
                    target = "Drafts"
            typ, _ = conn.append(
                _quote_mailbox(target),
                "\\Draft",
                imaplib.Time2Internaldate(time.time()),
                msg.as_bytes(),
            )
            if typ != "OK":
                raise RuntimeError(f"failed to save draft to {target!r}")
        return {"saved": True, "folder": target, "to": to_addrs, "subject": msg["Subject"]}

    if name == "mail_mark_read":
        uid = _validate_uid(args.get("uid"))
        folder = str(args.get("folder") or "INBOX").strip()
        mark_read = bool(args.get("read", True))
        op = "+FLAGS" if mark_read else "-FLAGS"
        with _connect_imap(cfg) as conn:
            typ, _ = conn.select(_quote_mailbox(folder), readonly=False)
            if typ != "OK":
                raise RuntimeError(f"failed to open folder {folder!r}")
            typ, _ = conn.uid("STORE", uid, op, "(\\Seen)")
            if typ != "OK":
                raise RuntimeError(f"failed to update \\Seen flag for UID {uid}")
        return {"ok": True, "uid": uid, "folder": folder, "read": mark_read}

    if name == "mail_move_message":
        uid = _validate_uid(args.get("uid"))
        src = str(args.get("source_folder") or "INBOX").strip()
        dst = _sanitize_header(str(args.get("dest_folder") or ""), "dest_folder")
        if not dst:
            raise ValueError("dest_folder is required")
        with _connect_imap(cfg) as conn:
            typ, _ = conn.select(_quote_mailbox(src), readonly=False)
            if typ != "OK":
                raise RuntimeError(f"failed to open folder {src!r}")
            typ, _ = conn.uid("COPY", uid, _quote_mailbox(dst))
            if typ != "OK":
                raise RuntimeError(f"failed to copy UID {uid} to {dst!r}")
            conn.uid("STORE", uid, "+FLAGS", "(\\Deleted)")
            conn.expunge()
        return {"moved": True, "uid": uid, "from": src, "to": dst}

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-mail", TOOLS, _call_tool)
