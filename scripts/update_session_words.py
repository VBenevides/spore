"""Bundle the 7772 alphabetic EFF words for five-word session identifiers."""

import argparse
import hashlib
import urllib.request
from pathlib import Path

URL = "https://www.eff.org/files/2016/07/18/eff_large_wordlist.txt"


def validate(data):
    rows = [line.split() for line in data.decode("ascii").splitlines()]
    if len(rows) not in (7772, 7776) or any(len(row) not in (1, 2) for row in rows):
        raise ValueError("expected the EFF source or generated word list")
    words = [row[-1] for row in rows if row[-1].isalpha()]
    if (
        len(words) != 7772
        or len(set(words)) != 7772
        or any(not w.islower() for w in words)
    ):
        raise ValueError("words must be unique lowercase ASCII letters")
    return ("\n".join(words) + "\n").encode("ascii")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check", action="store_true", help="validate the bundled list offline"
    )
    args = parser.parse_args()
    path = (
        Path(__file__).resolve().parents[1]
        / "crates/spore-harness/data/eff-large-wordlist.txt"
    )
    if args.check:
        data = validate(path.read_bytes())
    else:
        with urllib.request.urlopen(URL, timeout=30) as response:
            data = validate(response.read(256 * 1024))
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    print(f"Validated 7772 words; SHA-256: {hashlib.sha256(data).hexdigest()}")
