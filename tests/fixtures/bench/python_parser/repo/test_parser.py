import unittest
from parser import parse_csv


class TestParser(unittest.TestCase):
    def test_strips_whitespace(self):
        self.assertEqual(parse_csv("a, b , c"), ["a", "b", "c"])


if __name__ == "__main__":
    unittest.main()
