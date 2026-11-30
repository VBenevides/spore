"""Convert Spore's small Kitty RGBA icon into a crisp 16x14 half-block asset.

Usage: python scripts/generate_greeting.py .agent-work/icon/spore-small.ansi
Only the encoded image is read. Terminal commands are never executed.
"""

import argparse
import base64
import re
from pathlib import Path


def decode(source):
    if len(source) > 1024 * 1024:
        raise ValueError("icon exceeds 1 MiB")
    commands = re.findall(rb"\x1b_G(.*?)\x1b\\", source, re.DOTALL)
    if not commands:
        raise ValueError("missing Kitty image payload")
    header = commands[0].split(b";", 1)[0]
    fields = {
        key: value
        for key, value in (field.split(b"=", 1) for field in header.split(b","))
    }
    if fields.get(b"f") != b"32" or fields.get(b"a") != b"T":
        raise ValueError("expected a Kitty RGBA image")
    width, height = int(fields[b"s"]), int(fields[b"v"])
    if not (24 <= width <= 1024 and 22 <= height <= 1024):
        raise ValueError("invalid image dimensions")
    payload = b"".join(
        command.split(b";", 1)[1] for command in commands if b";" in command
    )
    rgba = base64.b64decode(payload, validate=True)
    if len(rgba) != width * height * 4:
        raise ValueError("invalid RGBA image size")
    return width, height, rgba


def convert(source, output_width=16, output_height=14):
    width, height, rgba = decode(source)
    if not (1 <= output_width <= width and 1 <= output_height <= height):
        raise ValueError("output dimensions exceed source dimensions")
    left, top, right, bottom = 0, 0, width, height
    if (output_width, output_height) != (width, height):
        visible = [index for index, alpha in enumerate(rgba[3::4]) if alpha]
        if visible:
            left = min(index % width for index in visible)
            right = max(index % width for index in visible) + 1
            top = min(index // width for index in visible)
            bottom = max(index // width for index in visible) + 1
    output = bytearray()
    for y in range(output_height):
        for x in range(output_width):
            # Sample source pixel centers without averaging neighboring colors.
            source_x = left + (2 * x + 1) * (right - left) // (2 * output_width)
            source_y = top + (2 * y + 1) * (bottom - top) // (2 * output_height)
            offset = (source_y * width + source_x) * 4
            output.extend(rgba[offset : offset + 4])
    return bytes(output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    output = Path(__file__).resolve().parents[1] / "crates/spore-tui/data/greeting.rgba"
    source = args.source.read_bytes()
    width, height, rgba = decode(source)
    if (width, height) != (144, 140):
        raise SystemExit("native greeting requires the supplied 144x140 small icon")
    outputs = {output: convert(source), output.with_name("greeting-kitty.rgba"): rgba}
    for path, image in outputs.items():
        if args.check:
            if path.read_bytes() != image:
                raise SystemExit(f"greeting asset is out of date: {path.name}")
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(image)
