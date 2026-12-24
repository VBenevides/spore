Fix `leftmost` in `search.py`.

It takes a sorted list and a target and returns the index of the first
occurrence of the target, or -1 when the target is absent.

Rules:

- `leftmost([1, 2, 2, 2, 3], 2)` returns 1.
- `leftmost([1, 2, 3], 9)` returns -1.
- `leftmost([], 1)` returns -1.
- The function must keep logarithmic behaviour: do not scan the whole list.

Check your work with:

```bash
python3 -c "from search import leftmost; print(leftmost([1,2,2,2,3], 2))"
```
