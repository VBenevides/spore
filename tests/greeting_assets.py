"""Offline source-pipeline checks for the greeting and readable session names."""

import base64
import importlib.util
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
KITTY_HEADER = b"\x1b_Ga=T,f=32,s=32,v=28;"


def module(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / f"{name}.py")
    assert spec is not None and spec.loader is not None
    loaded = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(loaded)
    return loaded


class GreetingAssets(unittest.TestCase):
    def test_rgba_conversion_does_not_execute_terminal_commands(self):
        rgba = bytes([11, 22, 33, 255]) * (24 * 22)
        source = (
            b"\x1b[?25l\x1b_Ga=T,f=32,s=24,v=22;"
            + base64.b64encode(rgba)
            + b"\x1b\\\x1b[?25h"
        )
        self.assertEqual(module("generate_greeting").convert(source, 24, 22), rgba)
        self.assertEqual(
            len((ROOT / "crates/spore-tui/data/greeting.rgba").read_bytes()),
            16 * 14 * 4,
        )

    def test_native_asset_preserves_the_supplied_original_pixels(self):
        native = ROOT / "crates/spore-tui/data/greeting-kitty.rgba"
        self.assertEqual(native.stat().st_size, 144 * 140 * 4)
        source = ROOT / ".agent-work/icon/spore-small.ansi"
        if source.exists():
            width, height, pixels = module("generate_greeting").decode(
                source.read_bytes()
            )
            self.assertEqual((width, height), (144, 140))
            self.assertEqual(native.read_bytes(), pixels)

    def test_fine_translucent_details_survive_in_the_bundled_resolution(self):
        rgba = bytearray(48 * 44 * 4)
        rgba[:4] = bytes([0, 220, 180, 24])
        rgba[4:8] = bytes([0, 200, 220, 255])
        source = b"\x1b_Ga=T,f=32,s=48,v=44;" + base64.b64encode(rgba) + b"\x1b\\"
        self.assertEqual(
            module("generate_greeting").convert(source, 48, 44), bytes(rgba)
        )

    def test_small_icon_sampling_does_not_blend_adjacent_colors(self):
        red, blue = bytes([255, 0, 0, 255]), bytes([0, 0, 255, 255])
        rgba = b"".join(
            blue if x % 2 and y % 2 else red for y in range(28) for x in range(32)
        )
        source = KITTY_HEADER + base64.b64encode(rgba) + b"\x1b\\"
        self.assertEqual(module("generate_greeting").convert(source), blue * (16 * 14))

    def test_transparent_padding_does_not_hide_the_icon_edges(self):
        color = bytes([0, 220, 180, 255])
        rgba = b"".join(
            color if y < 24 else bytes(4) for y in range(28) for _ in range(32)
        )
        source = KITTY_HEADER + base64.b64encode(rgba) + b"\x1b\\"
        self.assertEqual(module("generate_greeting").convert(source), color * (16 * 14))
        transparent = KITTY_HEADER + base64.b64encode(bytes(32 * 28 * 4)) + b"\x1b\\"
        self.assertEqual(
            module("generate_greeting").convert(transparent), bytes(16 * 14 * 4)
        )

    def test_invalid_images_are_rejected(self):
        convert = module("generate_greeting").convert
        for source in [
            b"not an image",
            b"x" * (1024 * 1024 + 1),
            b"\x1b_Ga=T,f=32,s=24,v=22;bad\x1b\\",
        ]:
            with self.assertRaises(ValueError):
                convert(source)

    def test_word_list_is_valid_without_source_download(self):
        words = ROOT / "crates/spore-harness/data/eff-large-wordlist.txt"
        data = words.read_bytes()
        self.assertEqual(module("update_session_words").validate(data), data)
        self.assertEqual(len(set(data.splitlines())), 7772)
        update_session_words = module("update_session_words")
        with self.assertRaises(ValueError):
            update_session_words.validate(b"fake-word")


if __name__ == "__main__":
    unittest.main(verbosity=2)
