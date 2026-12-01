def apply_discount(cents: int, pct: int) -> int:
    # BUG: adds discount instead of subtracting and forgets clamping
    if pct < 0:
        return cents
    return cents + (cents * pct) // 100
