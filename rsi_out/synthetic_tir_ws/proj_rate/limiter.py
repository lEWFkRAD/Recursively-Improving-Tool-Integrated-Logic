def refill_tokens(current: int, elapsed_sec: int, rate_per_sec: int, capacity: int) -> int:
    # BUG: ignores capacity cap and fails on negative elapsed
    return current + elapsed_sec * rate_per_sec
