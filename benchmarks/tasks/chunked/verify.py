from batches import chunked

assert chunked([1, 2, 3, 4, 5], 2) == [[1, 2], [3, 4], [5]]
assert chunked([1, 2, 3, 4], 2) == [[1, 2], [3, 4]]
assert chunked([], 3) == []
assert chunked([1], 5) == [[1]]
source = [1, 2, 3]
assert chunked(source, 2) == [[1, 2], [3]]
assert source == [1, 2, 3], "the input must not change"
try:
    chunked([1], 0)
except ValueError:
    pass
else:
    raise AssertionError("size 0 must raise ValueError")
print("ok")
