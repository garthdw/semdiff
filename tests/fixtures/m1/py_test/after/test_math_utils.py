import unittest

from math_utils import double


def test_double():
    assert double(2) == 4
    assert double(3) == 6


class TestDouble:
    def test_negative(self):
        assert double(-1) == -2


class DoubleCase(unittest.TestCase):
    def test_zero(self):
        self.assertEqual(double(0), 0)
        self.assertEqual(double(1), 2)
