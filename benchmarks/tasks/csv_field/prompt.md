Implement `field` in `csvout.py`.

It returns one CSV field. A field needs quotes when it holds a comma, a
double quote, a newline, or a leading or trailing space. Inside quotes, each
double quote is doubled. Every other field is returned unchanged.

Rules:

- `field('a')` returns `'a'` and `field('')` returns `''`.
- `field('a,b')` returns `'"a,b"'`.
- `field('a"b')` returns `'"a""b"'`.
- `field(' a')` returns `'" a"'`.
- `field('a\nb')` returns `'"a\nb"'`.

Check your work with:

```bash
python3 -c "from csvout import field; print(field('a,b'))"
```
