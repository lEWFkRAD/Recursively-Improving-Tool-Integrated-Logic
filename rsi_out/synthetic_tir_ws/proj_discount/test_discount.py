import unittest
from discount import apply_discount
class TestDiscount(unittest.TestCase):
    def test_ten_percent(self):
        self.assertEqual(apply_discount(10000, 10), 9000)
    def test_cap_100(self):
        self.assertEqual(apply_discount(10000, 120), 0)
    def test_zero(self):
        self.assertEqual(apply_discount(5000, 0), 5000)
