Fix `parse` in `settings.py`.

It reads simple settings text and returns a dict. Each data line is
`key=value`. Blank lines and lines that start with `#` or `;` are skipped.
The key and the value are stripped, and a later key replaces an earlier one.

Rules:

- `parse('a=1\nb = 2\n')` returns `{'a': '1', 'b': '2'}`.
- Comment lines and blank lines must not appear in the result.
- A data line without `=` raises `ValueError`.
- An empty text returns `{}`.

Check your work with:

```bash
python3 -c "from settings import parse; print(parse('a=1\\nb=2'))"
```
