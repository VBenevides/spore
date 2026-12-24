Implement `maxima` in `windows.py`.

It takes a list of numbers and a window size and returns the largest value
of each window, in order.

Rules:

- `maxima([1, 3, 2, 5, 4], 2)` returns `[3, 3, 5, 5]`.
- A window larger than the list returns `[]`.
- A size of 0 or less raises `ValueError`.
- An empty list returns `[]`.

Check your work with:

```bash
python3 -c "from windows import maxima; print(maxima([1,3,2,5,4], 2))"
```
