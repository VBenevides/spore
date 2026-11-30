from pathlib import Path

root = Path.cwd()
old = "fetch_user_record"
for path in root.rglob("*"):
    if path.is_file() and path.suffix in {".py", ".md"}:
        if old in path.read_text(encoding="utf-8"):
            raise AssertionError(f"old name still present in {path.name}")

from app import user_name, user_summary

assert user_name(1) == "Ada"
assert user_summary(2) == "user:Lin"
print("ok")
