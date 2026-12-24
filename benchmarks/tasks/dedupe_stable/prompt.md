Fix `dedupe` in `lists.py`.

It returns the list without duplicates and keeps the first occurrence order.

Rules:

- `dedupe([3, 1, 3, 2, 1])` returns `[3, 1, 2]`.
- `dedupe([])` returns `[]`.
- The input list must not change.
- The result must be a new list.

Check your work with:

```bash
python3 -c "from lists import dedupe; print(dedupe([3,1,3,2,1]))"
```
