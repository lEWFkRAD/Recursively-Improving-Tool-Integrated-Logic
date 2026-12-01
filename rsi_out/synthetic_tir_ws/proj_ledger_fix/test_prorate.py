import unittest
from prorate import prorate_cents
class TestProrate(unittest.TestCase):
    def test_half_year(self):
        self.assertEqual(prorate_cents(100000, 182, 365), 49863)
    def test_full_year(self):
        self.assertEqual(prorate_cents(100000, 365, 365), 100000)
    def test_over_year_clamped(self):
        self.assertEqual(prorate_cents(100000, 400, 365), 100000)
