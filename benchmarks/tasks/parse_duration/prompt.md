Implement `parse_duration` in `durations.py`.

It takes a text such as `1h30m` and returns the total seconds as an int.
Units are `s`, `m`, `h`, and `d`. A text may hold several groups.

Rules:

- `45s` returns 45, `1h30m` returns 5400, `1h1m1s` returns 3661.
- `2d` returns 172800.
- An empty text raises `ValueError`.
- An unknown unit or a stray character raises `ValueError`.

Check your work with:

```bash
python3 -c "from durations import parse_duration; print(parse_duration('1h30m'))"
```
