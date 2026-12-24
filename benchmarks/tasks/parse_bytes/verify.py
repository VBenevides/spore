from sizes import parse_size

assert parse_size("512") == 512
assert parse_size("1KB") == 1000
assert parse_size("1KiB") == 1024
assert parse_size("1.5MiB") == 1572864
assert parse_size("2GiB") == 2147483648
assert parse_size("1B") == 1
assert parse_size("3MB") == 3000000
for bad in ("", "1x", "KB", "1.5.5MB"):
    try:
        parse_size(bad)
    except ValueError:
        pass
    else:
        raise AssertionError(f"{bad!r} must raise ValueError")
print("ok")
