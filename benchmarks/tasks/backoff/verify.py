from retry import backoff

assert backoff(1) == 1
assert backoff(2) == 2
assert backoff(4) == 8
assert backoff(5) == 16
assert backoff(6) == 30
assert backoff(20) == 30
for bad in (0, -1):
    try:
        backoff(bad)
    except ValueError:
        pass
    else:
        raise AssertionError(f"{bad} must raise ValueError")
print("ok")
