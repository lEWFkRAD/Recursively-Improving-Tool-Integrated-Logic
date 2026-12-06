#!/usr/bin/env python3
"""Nous usage snapshot collector (runs on Omarchy, where Hermes owns the Nous OAuth state).

Fetches the account snapshot through Hermes's own portal client
(``hermes_cli.nous_account.get_nous_portal_account_info``) so token refresh
stays inside Hermes — Nous refresh tokens are single-use and reuse revokes
the session, so nothing else may call the token endpoint. Aggregates
per-model usage from the local Hermes state.db, writes a stats-only JSON
(no credentials) locally and pushes it to onyx's ~/.modesty/ where the
Modesty gateway serves it at /api/nous/usage.
"""
import json
import os
import sqlite3
import subprocess
import sys
import time
import uuid

HERMES_AGENT = os.path.expanduser("~/.hermes/hermes-agent")
STATE_DB = os.path.expanduser("~/.hermes/state.db")
LOCAL_OUT = os.path.expanduser("~/.modesty/nous_usage.json")
ONYX_HOST = os.environ.get("MODESTY_ONYX_SSH", "jeffrey-watts@100.95.193.120")
ONYX_REMOTE_PATH = ".modesty/nous_usage.json"

sys.path.insert(0, HERMES_AGENT)


def db_usage():
    out = {"all_time": [], "last_30d": []}
    if not os.path.exists(STATE_DB):
        return out
    try:
        conn = sqlite3.connect(f"file:{STATE_DB}?mode=ro", uri=True, timeout=10.0)
    except sqlite3.Error as exc:
        print(f"warning: failed to open Hermes state.db: {exc}", file=sys.stderr)
        return out
    try:
        cols = (
            "model, SUM(api_call_count), SUM(input_tokens), SUM(output_tokens), "
            "SUM(cache_read_tokens), SUM(cache_write_tokens), SUM(reasoning_tokens), COUNT(*)"
        )
        for row in conn.execute(
            f"SELECT {cols} FROM session_model_usage WHERE billing_provider='nous' "
            "GROUP BY model ORDER BY 2 DESC"
        ):
            out["all_time"].append(_usage_row(row))
        cut = time.time() - 30 * 86400
        for row in conn.execute(
            f"SELECT {cols} FROM session_model_usage WHERE billing_provider='nous' "
            "AND last_seen > ? GROUP BY model ORDER BY 2 DESC",
            (cut,),
        ):
            out["last_30d"].append(_usage_row(row))
    except sqlite3.Error as exc:
        print(f"warning: failed to query Hermes state.db: {exc}", file=sys.stderr)
    finally:
        conn.close()
    return out


def _usage_row(r):
    return {
        "model": r[0],
        "api_calls": r[1] or 0,
        "input_tokens": r[2] or 0,
        "output_tokens": r[3] or 0,
        "cache_read_tokens": r[4] or 0,
        "cache_write_tokens": r[5] or 0,
        "reasoning_tokens": r[6] or 0,
        "sessions": r[7] or 0,
    }


def account_snapshot():
    from hermes_cli.nous_account import get_nous_portal_account_info

    info = get_nous_portal_account_info(force_fresh=True)
    snap = {"available": bool(info.logged_in and not info.error), "source": "portal-account"}
    if info.error:
        snap["error"] = str(info.error)
    if not info.logged_in:
        return snap
    snap["paid_access"] = info.paid_service_access
    sub = info.subscription
    if sub is not None:
        snap["plan"] = sub.plan
        snap["monthly_charge_usd"] = sub.monthly_charge
        snap["renews_at"] = sub.current_period_end
        snap["subscription_credits_remaining_usd"] = sub.credits_remaining
        snap["rollover_credits_usd"] = sub.rollover_credits
    access = info.paid_service_access_info
    if access is not None:
        snap["purchased_credits_remaining_usd"] = access.purchased_credits_remaining
        snap["total_usable_credits_usd"] = access.total_usable_credits
        snap["member_spend_usd"] = access.member_spend_usd
        snap["member_spend_cap_usd"] = access.member_spend_cap_usd
        snap["member_spend_cap_exceeded"] = access.member_spend_cap_exceeded
    uw = info.usage_window
    if uw is not None:
        windows = []
        for g in uw.gauges or []:
            windows.append(
                {
                    "id": getattr(g, "id", None),
                    "label": getattr(g, "label", None),
                    "used_percent": round((getattr(g, "used_bp", 0) or 0) / 100.0, 2),
                    "resets_at_ms": getattr(g, "resets_at_ms", None),
                }
            )
        snap["windows"] = windows
        snap["keep_going_on_credits"] = uw.keep_going_on_credits
        snap["auto_top_up_enabled"] = uw.auto_top_up_enabled
        snap["paused_reason"] = uw.paused_reason
    return snap


def main():
    snap = {"fetched_at": int(time.time()), "account": account_snapshot(), "usage": db_usage()}
    os.makedirs(os.path.dirname(LOCAL_OUT), exist_ok=True)
    nonce = f"{os.getpid()}.{uuid.uuid4().hex[:8]}"
    tmp = f"{LOCAL_OUT}.tmp.{nonce}"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            fd = -1
            json.dump(snap, f, indent=1)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, LOCAL_OUT)
    except Exception:
        if fd >= 0:
            os.close(fd)
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise
    # Atomic remote push: scp to unique .tmp then ssh mv -f into place.
    remote_tmp = f"{ONYX_REMOTE_PATH}.tmp.{nonce}"
    ssh_opts = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=20"]
    pushed = False
    r = subprocess.run(
        ["scp", "-q", *ssh_opts, LOCAL_OUT, f"{ONYX_HOST}:{remote_tmp}"],
        capture_output=True,
        text=True,
        timeout=60,
    )
    if r.returncode != 0:
        print(f"warning: scp to onyx failed: {r.stderr.strip()}", file=sys.stderr)
    else:
        mv = subprocess.run(
            ["ssh", *ssh_opts, ONYX_HOST, "mv", "-f", remote_tmp, ONYX_REMOTE_PATH],
            capture_output=True,
            text=True,
            timeout=30,
        )
        if mv.returncode != 0:
            print(f"warning: atomic remote rename on onyx failed: {mv.stderr.strip()}", file=sys.stderr)
        else:
            pushed = True
    print(json.dumps({"available": snap["account"].get("available"), "pushed": pushed}))


if __name__ == "__main__":
    main()
