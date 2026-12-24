#!/usr/bin/env python3
"""Fail when a Cobertura coverage report is below the project baseline."""

from __future__ import annotations

import argparse
import sys
import xml.etree.ElementTree as ET
from pathlib import Path


def coverage_percent(report: Path) -> tuple[float, int, int]:
    root = ET.parse(report).getroot()
    covered = int(root.attrib.get("lines-covered", "0"))
    valid = int(root.attrib.get("lines-valid", "0"))
    if valid <= 0:
        raise ValueError("coverage report has no coverable lines")
    return covered * 100.0 / valid, covered, valid


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--report", type=Path, default=Path("coverage.xml"))
    parser.add_argument("--minimum", type=float, required=True)
    args = parser.parse_args()
    try:
        percent, covered, valid = coverage_percent(args.report)
    except (OSError, ET.ParseError, ValueError) as error:
        print(f"coverage check failed: {error}", file=sys.stderr)
        return 2
    print(
        f"coverage: {percent:.1f}% ({covered}/{valid} lines), "
        f"minimum {args.minimum:.1f}%"
    )
    if percent + 1e-9 < args.minimum:
        print("coverage is below the baseline", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
