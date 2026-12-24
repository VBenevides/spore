Implement `truncate_middle` in `truncate.py`.

It keeps a text of at most `limit` characters. A longer text keeps the head
and the tail and puts the single character `…` between them.

Rules:

- `truncate_middle('abcdef', 6)` returns `'abcdef'`.
- `truncate_middle('abcdef', 5)` returns `'ab…ef'`.
- `truncate_middle('abcdef', 4)` returns `'ab…f'`.
- The head keeps the extra character when the split is uneven.
- A limit below 1 raises `ValueError`.

Check your work with:

```bash
python3 -c "from truncate import truncate_middle; print(truncate_middle('abcdef', 5))"
```
