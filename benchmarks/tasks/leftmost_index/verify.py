from search import leftmost

assert leftmost([1, 2, 2, 2, 3], 2) == 1
assert leftmost([1, 2, 3], 9) == -1
assert leftmost([], 1) == -1
assert leftmost([1], 1) == 0
assert leftmost([2, 2, 2], 2) == 0
assert leftmost([1, 3, 5, 7], 7) == 3
assert leftmost([1, 3, 5, 7], 1) == 0
print("ok")
