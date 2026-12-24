Implement `parse_size` in `sizes.py`.

It turns a size text into a whole number of bytes. A plain number has no
unit. Units are `B`, `KB`, `MB`, `GB` with 1000 steps, and `KiB`, `MiB`,
`GiB` with 1024 steps.

Rules:

- `parse_size('512')` returns 512 and `parse_size('1KB')` returns 1000.
- `parse_size('1KiB')` returns 1024 and `parse_size('1.5MiB')` returns
  1572864.
- `parse_size('2GiB')` returns 2147483648.
- An unknown unit or an empty text raises `ValueError`.

Check your work with:

```bash
python3 -c "from sizes import parse_size; print(parse_size('1.5MiB'))"
```
