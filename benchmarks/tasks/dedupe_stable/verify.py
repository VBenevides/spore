from lists import dedupe

assert dedupe([3, 1, 3, 2, 1]) == [3, 1, 2]
assert dedupe([]) == []
source = [9, 9, 8]
result = dedupe(source)
assert result == [9, 8]
assert result is not source
assert source == [9, 9, 8], "the input must not change"
assert dedupe(["a", "b", "a"]) == ["a", "b"]
print("ok")
