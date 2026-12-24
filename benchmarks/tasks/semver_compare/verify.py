from versions import compare_versions

assert compare_versions("1.10.0", "1.9.0") == 1
assert compare_versions("0.2.0", "0.2.0") == 0
assert compare_versions("0.1.0", "0.2.0") == -1
assert compare_versions("2.0.0", "1.99.99") == 1
assert compare_versions("1.2.3", "1.2.3") == 0
for bad in ("1.2", "1.2.x", "", "1.2.3.999"):
    try:
        compare_versions(bad, "1.2.3")
    except ValueError:
        pass
    else:
        raise AssertionError(f"{bad!r} must raise ValueError")
print("ok")
