Implement `top_words` in `words.py`.

It takes a text and a count `k` and returns the `k` most common words.
A word is a run of letters and digits, compared in lower case.

Rules:

- Order by count, highest first.
- Words with the same count keep the order they first appear in.
- `top_words('b a b c a b', 2)` returns `['b', 'a']`.
- `k` of 0 or less returns `[]`, and `k` larger than the word count returns
  every word.

Check your work with:

```bash
python3 -c "from words import top_words; print(top_words('b a b c a b', 2))"
```
