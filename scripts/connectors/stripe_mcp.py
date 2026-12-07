#!/usr/bin/env python3
"""Zero-dependency Stripe API v1 MCP connector for Modesty."""
from __future__ import annotations

import os
from typing import Any

from _mcp_common import (
    clamp_int,
    encode_stripe_form,
    http_json_request,
    run_mcp_server,
    tool_spec,
    validate_path_segment,
)

STRIPE_API_BASE = "https://api.stripe.com/v1"


def _api_key() -> str:
    key = os.environ.get("STRIPE_API_KEY", "").strip()
    if not key:
        raise RuntimeError(
            "STRIPE_API_KEY is not set (configure the Stripe connector in Modesty)"
        )
    return key


def _stripe_request(
    method: str,
    path: str,
    *,
    params: dict[str, Any] | None = None,
    form: dict[str, Any] | None = None,
) -> Any:
    return http_json_request(
        method,
        f"{STRIPE_API_BASE}{path}",
        headers={"Authorization": f"Bearer {_api_key()}"},
        params=params,
        form_body=encode_stripe_form(form) if form is not None else None,
    )


def _fmt_amount(amount: Any, currency: Any) -> str:
    if amount is None:
        return ""
    cur = str(currency or "usd").upper()
    try:
        return f"{int(amount) / 100:.2f} {cur}"
    except Exception:
        return f"{amount} {cur}"


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "stripe_get_balance",
        "Get current Stripe available and pending account balances (also verifies API key).",
        read_only=True,
    ),
    tool_spec(
        "stripe_list_customers",
        "List Stripe customers, optionally filtered by email.",
        properties={
            "email": {"type": "string", "description": "Optional exact customer email filter."},
            "limit": {"type": "integer", "description": "Max results (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "stripe_get_customer",
        "Retrieve full details for a Stripe customer by ID (cus_...).",
        properties={
            "customer_id": {"type": "string", "description": "Stripe customer ID (cus_...)."},
        },
        required=["customer_id"],
        read_only=True,
    ),
    tool_spec(
        "stripe_list_invoices",
        "List Stripe invoices, optionally filtered by customer or status.",
        properties={
            "customer": {"type": "string", "description": "Optional customer ID (cus_...)."},
            "status": {
                "type": "string",
                "description": "Optional status: draft, open, paid, uncollectible, void.",
            },
            "limit": {"type": "integer", "description": "Max results (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "stripe_list_subscriptions",
        "List Stripe subscriptions, optionally filtered by customer or status.",
        properties={
            "customer": {"type": "string", "description": "Optional customer ID."},
            "status": {"type": "string", "description": "Optional status (active, past_due, canceled, all)."},
            "limit": {"type": "integer", "description": "Max results (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "stripe_list_payment_intents",
        "List recent Stripe PaymentIntents.",
        properties={
            "customer": {"type": "string", "description": "Optional customer ID."},
            "limit": {"type": "integer", "description": "Max results (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "stripe_list_charges",
        "List recent Stripe charges.",
        properties={
            "customer": {"type": "string", "description": "Optional customer ID."},
            "limit": {"type": "integer", "description": "Max results (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "stripe_list_products",
        "List Stripe products.",
        properties={
            "active": {"type": "boolean", "description": "Filter by active flag."},
            "limit": {"type": "integer", "description": "Max results (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "stripe_list_prices",
        "List Stripe prices, optionally filtered by product ID.",
        properties={
            "product": {"type": "string", "description": "Optional product ID (prod_...)."},
            "active": {"type": "boolean", "description": "Filter by active flag."},
            "limit": {"type": "integer", "description": "Max results (1-50, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "stripe_create_customer",
        "Create a new Stripe customer.",
        properties={
            "name": {"type": "string", "description": "Customer full name or company."},
            "email": {"type": "string", "description": "Customer email."},
            "description": {"type": "string", "description": "Optional internal notes."},
        },
        required=["email"],
        read_only=False,
    ),
    tool_spec(
        "stripe_create_invoice_draft",
        "Create a draft Stripe invoice for a customer (does not finalize or charge automatically).",
        properties={
            "customer": {"type": "string", "description": "Stripe customer ID (cus_...)."},
            "description": {"type": "string", "description": "Invoice description / memo."},
            "days_until_due": {"type": "integer", "description": "Net payment days (default 30).", "default": 30},
        },
        required=["customer"],
        read_only=False,
    ),
    tool_spec(
        "stripe_create_payment_link",
        "Create a Stripe Payment Link for a given Price ID.",
        properties={
            "price_id": {"type": "string", "description": "Stripe Price ID (price_...)."},
            "quantity": {"type": "integer", "description": "Quantity (default 1).", "default": 1},
        },
        required=["price_id"],
        read_only=False,
    ),
    tool_spec(
        "stripe_create_refund",
        "Issue a Stripe refund for a charge or payment_intent.",
        properties={
            "payment_intent": {"type": "string", "description": "PaymentIntent ID (pi_...)."},
            "charge": {"type": "string", "description": "Charge ID (ch_...)."},
            "amount": {"type": "integer", "description": "Optional partial refund amount in smallest currency unit (e.g. cents)."},
            "reason": {"type": "string", "description": "Optional reason: duplicate, fraudulent, requested_by_customer."},
        },
        read_only=False,
        destructive=True,
    ),
    tool_spec(
        "stripe_cancel_subscription",
        "Cancel an active Stripe subscription immediately or at period end.",
        properties={
            "subscription_id": {"type": "string", "description": "Stripe subscription ID (sub_...)."},
            "at_period_end": {
                "type": "boolean",
                "description": "If true, schedule cancellation at end of current billing period (default true).",
                "default": True,
            },
        },
        required=["subscription_id"],
        read_only=False,
        destructive=True,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "stripe_get_balance":
        b = _stripe_request("GET", "/balance")
        return {
            "livemode": b.get("livemode"),
            "available": [
                {"amount": a.get("amount"), "currency": a.get("currency"), "formatted": _fmt_amount(a.get("amount"), a.get("currency"))}
                for a in (b.get("available") or [])
            ],
            "pending": [
                {"amount": a.get("amount"), "currency": a.get("currency"), "formatted": _fmt_amount(a.get("amount"), a.get("currency"))}
                for a in (b.get("pending") or [])
            ],
        }

    if name == "stripe_list_customers":
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        resp = _stripe_request("GET", "/customers", params={"email": args.get("email"), "limit": limit})
        return [
            {
                "id": c.get("id"),
                "name": c.get("name"),
                "email": c.get("email"),
                "created": c.get("created"),
                "currency": c.get("currency"),
            }
            for c in (resp.get("data") or [])
        ]

    if name == "stripe_get_customer":
        cid = validate_path_segment(args.get("customer_id"), "customer_id")
        return _stripe_request("GET", f"/customers/{cid}")

    if name == "stripe_list_invoices":
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        resp = _stripe_request(
            "GET",
            "/invoices",
            params={"customer": args.get("customer"), "status": args.get("status"), "limit": limit},
        )
        return [
            {
                "id": inv.get("id"),
                "number": inv.get("number"),
                "customer": inv.get("customer"),
                "customer_email": inv.get("customer_email"),
                "status": inv.get("status"),
                "amount_due": _fmt_amount(inv.get("amount_due"), inv.get("currency")),
                "amount_paid": _fmt_amount(inv.get("amount_paid"), inv.get("currency")),
                "hosted_invoice_url": inv.get("hosted_invoice_url"),
                "created": inv.get("created"),
            }
            for inv in (resp.get("data") or [])
        ]

    if name == "stripe_list_subscriptions":
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        resp = _stripe_request(
            "GET",
            "/subscriptions",
            params={"customer": args.get("customer"), "status": args.get("status"), "limit": limit},
        )
        return [
            {
                "id": s.get("id"),
                "customer": s.get("customer"),
                "status": s.get("status"),
                "cancel_at_period_end": s.get("cancel_at_period_end"),
                "current_period_end": s.get("current_period_end"),
            }
            for s in (resp.get("data") or [])
        ]

    if name == "stripe_list_payment_intents":
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        resp = _stripe_request(
            "GET",
            "/payment_intents",
            params={"customer": args.get("customer"), "limit": limit},
        )
        return [
            {
                "id": p.get("id"),
                "amount": _fmt_amount(p.get("amount"), p.get("currency")),
                "status": p.get("status"),
                "customer": p.get("customer"),
                "description": p.get("description"),
                "created": p.get("created"),
            }
            for p in (resp.get("data") or [])
        ]

    if name == "stripe_list_charges":
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        resp = _stripe_request(
            "GET",
            "/charges",
            params={"customer": args.get("customer"), "limit": limit},
        )
        return [
            {
                "id": ch.get("id"),
                "amount": _fmt_amount(ch.get("amount"), ch.get("currency")),
                "paid": ch.get("paid"),
                "refunded": ch.get("refunded"),
                "status": ch.get("status"),
                "customer": ch.get("customer"),
                "receipt_url": ch.get("receipt_url"),
                "created": ch.get("created"),
            }
            for ch in (resp.get("data") or [])
        ]

    if name == "stripe_list_products":
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        resp = _stripe_request("GET", "/products", params={"active": args.get("active"), "limit": limit})
        return [
            {"id": p.get("id"), "name": p.get("name"), "active": p.get("active"), "description": p.get("description")}
            for p in (resp.get("data") or [])
        ]

    if name == "stripe_list_prices":
        limit = clamp_int(args.get("limit"), 20, 1, 50)
        resp = _stripe_request(
            "GET",
            "/prices",
            params={"product": args.get("product"), "active": args.get("active"), "limit": limit},
        )
        return [
            {
                "id": p.get("id"),
                "product": p.get("product"),
                "active": p.get("active"),
                "unit_amount": _fmt_amount(p.get("unit_amount"), p.get("currency")),
                "recurring": p.get("recurring"),
            }
            for p in (resp.get("data") or [])
        ]

    if name == "stripe_create_customer":
        form = {
            "email": str(args.get("email") or "").strip(),
            "name": args.get("name"),
            "description": args.get("description"),
        }
        return _stripe_request("POST", "/customers", form=form)

    if name == "stripe_create_invoice_draft":
        form = {
            "customer": validate_path_segment(args.get("customer"), "customer"),
            "collection_method": "send_invoice",
            "days_until_due": clamp_int(args.get("days_until_due"), 30, 1, 365),
            "auto_advance": False,
            "description": args.get("description"),
        }
        return _stripe_request("POST", "/invoices", form=form)

    if name == "stripe_create_payment_link":
        price_id = validate_path_segment(args.get("price_id"), "price_id")
        qty = clamp_int(args.get("quantity"), 1, 1, 1000)
        return _stripe_request(
            "POST",
            "/payment_links",
            form={"line_items": [{"price": price_id, "quantity": qty}]},
        )

    if name == "stripe_create_refund":
        pi = args.get("payment_intent")
        ch = args.get("charge")
        if not pi and not ch:
            raise ValueError("either payment_intent or charge is required")
        form: dict[str, Any] = {}
        if pi:
            form["payment_intent"] = validate_path_segment(pi, "payment_intent")
        if ch:
            form["charge"] = validate_path_segment(ch, "charge")
        if args.get("amount") is not None:
            form["amount"] = clamp_int(args.get("amount"), 1, 1, 100_000_000)
        if args.get("reason"):
            form["reason"] = str(args["reason"]).strip()
        return _stripe_request("POST", "/refunds", form=form)

    if name == "stripe_cancel_subscription":
        sub_id = validate_path_segment(args.get("subscription_id"), "subscription_id")
        if args.get("at_period_end", True):
            return _stripe_request(
                "POST",
                f"/subscriptions/{sub_id}",
                form={"cancel_at_period_end": True},
            )
        return _stripe_request("DELETE", f"/subscriptions/{sub_id}")

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-stripe", TOOLS, _call_tool)
