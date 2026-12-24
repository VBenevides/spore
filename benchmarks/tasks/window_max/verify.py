from windows import maxima

assert maxima([1, 3, 2, 5, 4], 2) == [3, 3, 5, 5]
assert maxima([1, 3, 2, 5, 4], 5) == [5]
assert maxima([1, 3, 2, 5, 4], 6) == []
assert maxima([], 1) == []
assert maxima([7], 1) == [7]
assert maxima([4, 4, 4], 2) == [4, 4]
try:
    maxima([1], 0)
except ValueError:
    pass
else:
    raise AssertionError("size 0 must raise ValueError")
print("ok")
