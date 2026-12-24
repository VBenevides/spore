from settings import parse

assert parse("a=1\nb = 2\n") == {"a": "1", "b": "2"}
assert parse("") == {}
assert parse("# note\n; other\n\na=1") == {"a": "1"}
assert parse("a=1\na=2") == {"a": "2"}
assert parse("k=a=b") == {"k": "a=b"}
assert parse("x =  1  ") == {"x": "1"}
try:
    parse("broken")
except ValueError:
    pass
else:
    raise AssertionError("a line without '=' must raise ValueError")
print("ok")
