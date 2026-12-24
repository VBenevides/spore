Fix `encode` in `rle.py`.

`encode(text)` returns the run-length form: each run of one character becomes
the character followed by its count. `decode(text)` reverses it and is
already correct.

Rules:

- `encode('aaabbc')` returns `'a3b2c1'`.
- `encode('')` returns `''`.
- A run of one character still carries the count 1.
- `decode(encode(text))` returns the input for every text.

Check your work with:

```bash
python3 -c "from rle import encode; print(encode('aaabbc'))"
```
