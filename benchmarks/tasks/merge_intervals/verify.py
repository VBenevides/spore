from intervals import merge_intervals

assert merge_intervals([[5, 7], [1, 3], [2, 4]]) == [[1, 4], [5, 7]]
assert merge_intervals([[1, 2], [2, 3]]) == [[1, 3]]
assert merge_intervals([[1, 5], [2, 3]]) == [[1, 5]]
assert merge_intervals([]) == []
source = [[5, 7], [1, 3]]
merge_intervals(source)
assert source == [[5, 7], [1, 3]], "the input must not change"
assert merge_intervals([[3, 4], [1, 2]]) == [[1, 2], [3, 4]]
print("ok")
