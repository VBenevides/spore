import unittest

from app import user_name, user_summary


class AppTest(unittest.TestCase):
    def test_name(self):
        self.assertEqual(user_name(1), "Ada")

    def test_summary(self):
        self.assertEqual(user_summary(2), "user:Lin")


if __name__ == "__main__":
    unittest.main()
