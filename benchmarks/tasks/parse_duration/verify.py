from durations import parse_duration

assert parse_duration("45s") == 45
assert parse_duration("1h30m") == 5400
assert parse_duration("1h1m1s") == 3661
assert parse_duration("2d") == 172800
for bad in ("", "1x", "10", "1h30"):
    try:
        parse_duration(bad)
    except ValueError:
        pass
    else:
        raise AssertionError(f"{bad!r} must raise ValueError")
print("ok")
