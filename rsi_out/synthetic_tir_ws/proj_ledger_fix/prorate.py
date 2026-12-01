def prorate_cents(annual_cents: int, active_days: int, year_days: int = 365) -> int:
    # BUG: integer-divides annual_cents by year_days BEFORE multiplying, losing precision
    if active_days <= 0:
        return 0
    return (annual_cents // year_days) * active_days
