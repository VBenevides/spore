Fix `chunked` in `batches.py`.

It splits a list into lists of length `size`. The last chunk keeps the
remaining items even when it is shorter.

Rules:

- `chunked([1, 2, 3, 4, 5], 2)` returns `[[1, 2], [3, 4], [5]]`.
- `chunked([], 3)` returns `[]`.
- A size of 0 or less raises `ValueError`.
- The input list must not change.

Check your work with:

```bash
python3 -c "from batches import chunked; print(chunked([1,2,3,4,5], 2))"
```
