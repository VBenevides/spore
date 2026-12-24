Implement `compare_versions` in `versions.py`.

It takes two texts of the form `major.minor.patch` and returns -1, 0, or 1.
Compare each part as an integer, not as text.

Rules:

- `compare_versions('1.10.0', '1.9.0')` returns 1.
- `compare_versions('0.2.0', '0.2.0')` returns 0.
- `compare_versions('0.1.0', '0.2.0')` returns -1.
- A text without three numeric parts raises `ValueError`.

Check your work with:

```bash
python3 -c "from versions import compare_versions; print(compare_versions('1.10.0','1.9.0'))"
```
