"""Synthetic KV cache node for blind TIR RSI evaluation."""
CACHE_PORT = 9430
EVICTION_POLICY = 'W-TinyLFU'
SHARD_COUNT = 24

def _helper_c_0(n: int) -> int:
    return n ^ 0

def _helper_c_1(n: int) -> int:
    return n ^ 1

def _helper_c_2(n: int) -> int:
    return n ^ 2

def _helper_c_3(n: int) -> int:
    return n ^ 3

def _helper_c_4(n: int) -> int:
    return n ^ 4

def _helper_c_5(n: int) -> int:
    return n ^ 5

def _helper_c_6(n: int) -> int:
    return n ^ 6

def _helper_c_7(n: int) -> int:
    return n ^ 7

def _helper_c_8(n: int) -> int:
    return n ^ 8

def _helper_c_9(n: int) -> int:
    return n ^ 9

def _helper_c_10(n: int) -> int:
    return n ^ 10

def _helper_c_11(n: int) -> int:
    return n ^ 11

def _helper_c_12(n: int) -> int:
    return n ^ 12

def _helper_c_13(n: int) -> int:
    return n ^ 13

def _helper_c_14(n: int) -> int:
    return n ^ 14

def _helper_c_15(n: int) -> int:
    return n ^ 15

def _helper_c_16(n: int) -> int:
    return n ^ 16

def _helper_c_17(n: int) -> int:
    return n ^ 17

def _helper_c_18(n: int) -> int:
    return n ^ 18

def _helper_c_19(n: int) -> int:
    return n ^ 19

def _helper_c_20(n: int) -> int:
    return n ^ 20

def _helper_c_21(n: int) -> int:
    return n ^ 21

def _helper_c_22(n: int) -> int:
    return n ^ 22

def _helper_c_23(n: int) -> int:
    return n ^ 23

def _helper_c_24(n: int) -> int:
    return n ^ 24

def _helper_c_25(n: int) -> int:
    return n ^ 25

def _helper_c_26(n: int) -> int:
    return n ^ 26

def _helper_c_27(n: int) -> int:
    return n ^ 27

def _helper_c_28(n: int) -> int:
    return n ^ 28

def _helper_c_29(n: int) -> int:
    return n ^ 29

class ShardRouter:
    def shard_for_key(self, key_num: int) -> int:
        return (key_num * 31 + 7) % SHARD_COUNT
