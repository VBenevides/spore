"""Tests for the Kitty greeting asset converter."""

from __future__ import annotations

import base64
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import generate_greeting


def kitty_frame(width: int, height: int, rgba: bytes) -> bytes:
    header = f"f=32,a=T,s={width},v={height};".encode()
    return b"\x1b_G" + header + base64.b64encode(rgba) + b"\x1b\\"


def source_rgba(width: int = 24, height: int = 22) -> bytes:
    return bytes(width * height * 4)


class GreetingConversionTests(unittest.TestCase):
    def test_decode_reads_rgba_payload(self) -> None:
        rgba = source_rgba()
        self.assertEqual(
            generate_greeting.decode(kitty_frame(24, 22, rgba)), (24, 22, rgba)
        )

    def test_decode_rejects_oversized_source(self) -> None:
        with self.assertRaisesRegex(ValueError, "1 MiB"):
            generate_greeting.decode(b"x" * (1024 * 1024 + 1))

    def test_decode_rejects_missing_payload(self) -> None:
        with self.assertRaisesRegex(ValueError, "missing"):
            generate_greeting.decode(b"not a kitty frame")

    def test_decode_rejects_rgba_size_mismatch(self) -> None:
        with self.assertRaisesRegex(ValueError, "RGBA"):
            generate_greeting.decode(kitty_frame(24, 22, b"\x00\x00\x00\x00"))

    def test_convert_rejects_output_larger_than_source(self) -> None:
        with self.assertRaisesRegex(ValueError, "exceed"):
            generate_greeting.convert(kitty_frame(24, 22, source_rgba()), 25, 1)


if __name__ == "__main__":
    unittest.main()
