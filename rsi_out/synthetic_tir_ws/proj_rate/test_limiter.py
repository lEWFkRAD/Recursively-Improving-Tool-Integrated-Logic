import unittest
from limiter import refill_tokens
class TestLimiter(unittest.TestCase):
    def test_normal(self):
        self.assertEqual(refill_tokens(10, 3, 5, 50), 25)
    def test_capped(self):
        self.assertEqual(refill_tokens(40, 10, 5, 50), 50)
    def test_negative_elapsed(self):
        self.assertEqual(refill_tokens(20, -4, 5, 50), 20)
