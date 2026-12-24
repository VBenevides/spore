Fix `slugify` in `slugs.py`.

It turns a title into a slug: lower case, and each run of characters that is
not a letter or a digit becomes one `-`. Leading and trailing `-` are
removed.

Rules:

- `slugify('Hello, World!')` returns `'hello-world'`.
- `slugify('  A  B  ')` returns `'a-b'`.
- `slugify('---')` returns `''`.
- `slugify('a1---b2')` returns `'a1-b2'`.

Check your work with:

```bash
python3 -c "from slugs import slugify; print(slugify('Hello, World!'))"
```
