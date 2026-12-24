Fix `merge_intervals` in `intervals.py`.

It takes a list of `[start, end)` pairs and returns the merged list, sorted
by start. Two pairs merge when they overlap or touch at one point.

Rules:

- `[[5, 7], [1, 3], [2, 4]]` returns `[[1, 4], [5, 7]]`.
- `[[1, 2], [2, 3]]` returns `[[1, 3]]`.
- `[[1, 5], [2, 3]]` returns `[[1, 5]]`.
- An empty list returns `[]`.
- The input list must not be changed.

Check your work with:

```bash
python3 -c "from intervals import merge_intervals; print(merge_intervals([[5,7],[1,3]]))"
```
