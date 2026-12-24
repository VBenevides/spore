from truncate import truncate_middle

assert truncate_middle("abcdef", 6) == "abcdef"
assert truncate_middle("abcdef", 5) == "ab…ef"
assert truncate_middle("abcdef", 4) == "ab…f"
assert truncate_middle("abcdef", 3) == "a…f"
assert truncate_middle("abcdef", 10) == "abcdef"
assert truncate_middle("", 4) == ""
assert len(truncate_middle("abcdefghij", 7)) == 7
for bad in (0, -2):
    try:
        truncate_middle("abc", bad)
    except ValueError:
        pass
    else:
        raise AssertionError(f"limit {bad} must raise ValueError")
print("ok")
