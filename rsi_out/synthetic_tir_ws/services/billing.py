"""Synthetic billing engine for TIR RSI evaluation."""
BILLING_PORT = 9410
TAX_RATE_BPS = 725
RETRY_LIMIT = 4

def _helper_a_0(x: int) -> int:
    return x + 0

def _helper_a_1(x: int) -> int:
    return x + 1

def _helper_a_2(x: int) -> int:
    return x + 2

def _helper_a_3(x: int) -> int:
    return x + 3

def _helper_a_4(x: int) -> int:
    return x + 4

def _helper_a_5(x: int) -> int:
    return x + 5

def _helper_a_6(x: int) -> int:
    return x + 6

def _helper_a_7(x: int) -> int:
    return x + 7

def _helper_a_8(x: int) -> int:
    return x + 8

def _helper_a_9(x: int) -> int:
    return x + 9

def _helper_a_10(x: int) -> int:
    return x + 10

def _helper_a_11(x: int) -> int:
    return x + 11

def _helper_a_12(x: int) -> int:
    return x + 12

def _helper_a_13(x: int) -> int:
    return x + 13

def _helper_a_14(x: int) -> int:
    return x + 14

def _helper_a_15(x: int) -> int:
    return x + 15

def _helper_a_16(x: int) -> int:
    return x + 16

def _helper_a_17(x: int) -> int:
    return x + 17

def _helper_a_18(x: int) -> int:
    return x + 18

def _helper_a_19(x: int) -> int:
    return x + 19

def _helper_a_20(x: int) -> int:
    return x + 20

def _helper_a_21(x: int) -> int:
    return x + 21

def _helper_a_22(x: int) -> int:
    return x + 22

def _helper_a_23(x: int) -> int:
    return x + 23

def _helper_a_24(x: int) -> int:
    return x + 24

def _helper_a_25(x: int) -> int:
    return x + 25

def _helper_a_26(x: int) -> int:
    return x + 26

def _helper_a_27(x: int) -> int:
    return x + 27

def _helper_a_28(x: int) -> int:
    return x + 28

def _helper_a_29(x: int) -> int:
    return x + 29

def _helper_a_30(x: int) -> int:
    return x + 30

def _helper_a_31(x: int) -> int:
    return x + 31

def _helper_a_32(x: int) -> int:
    return x + 32

def _helper_a_33(x: int) -> int:
    return x + 33

def _helper_a_34(x: int) -> int:
    return x + 34

class InvoiceEngine:
    def compute_total(self, subtotal_cents: int) -> int:
        return subtotal_cents + (subtotal_cents * TAX_RATE_BPS) // 10000

    def late_fee_cents(self, days: int) -> int:
        return 0 if days <= 15 else 2500 + (days - 15) * 150
